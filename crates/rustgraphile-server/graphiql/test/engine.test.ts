// Tests for the GraphiQL engine (completion, formatting, highlighting).
// Runs with `npm test` from the graphiql directory; no database needed.
import { test } from "node:test";
import assert from "node:assert/strict";
import * as engine from "../src/engine.ts";
import type { Roots, SchemaType, TypeKind, TypeRef } from "../src/schema.ts";

const named = (kind: TypeKind, name: string): TypeRef => ({ kind, name, ofType: null });
const nonNull = (inner: TypeRef): TypeRef => ({ kind: "NON_NULL", name: null, ofType: inner });
const list = (inner: TypeRef): TypeRef => ({ kind: "LIST", name: null, ofType: inner });
const object = (name: string) => named("OBJECT", name);
const scalar = (name: string) => named("SCALAR", name);

// A small schema with the shapes the editor has to handle.
const SCHEMA: SchemaType[] = [
  { kind: "OBJECT", name: "Query", fields: [
    { name: "allUsers", args: [{ name: "first", type: scalar("Int") }, { name: "after", type: scalar("String") }], type: nonNull(object("UsersConnection")) },
    { name: "userById", args: [{ name: "id", type: nonNull(scalar("Int")) }], type: object("User") },
    { name: "postsWithStatus", args: [{ name: "status", type: named("ENUM", "PostStatus") }], type: object("Post") },
    { name: "items", args: [], type: list(named("INTERFACE", "Item")) },
    { name: "searchUsers", args: [{ name: "filter", type: named("INPUT_OBJECT", "UserFilter") }], type: nonNull(object("UsersConnection")) },
  ] },
  { kind: "OBJECT", name: "UsersConnection", fields: [
    { name: "nodes", args: [], type: nonNull(list(nonNull(object("User")))) },
    { name: "totalCount", args: [], type: nonNull(scalar("Int")) },
  ] },
  { kind: "OBJECT", name: "User", description: "Application users.", fields: [
    { name: "username", description: "Login name.", args: [], type: nonNull(scalar("String")) },
    { name: "nodeId", args: [], type: nonNull(scalar("ID")) },
    { name: "postsByAuthorId", args: [], type: nonNull(object("PostsConnection")) },
    { name: "tags", args: [], type: list(scalar("String")) },
  ] },
  { kind: "OBJECT", name: "PostsConnection", fields: [
    { name: "nodes", args: [], type: nonNull(list(nonNull(object("Post")))) },
  ] },
  { kind: "OBJECT", name: "Post", fields: [
    { name: "headline", args: [], type: nonNull(scalar("String")) },
    { name: "status", args: [], type: named("ENUM", "PostStatus") },
  ] },
  { kind: "ENUM", name: "PostStatus", enumValues: [{ name: "DRAFT" }, { name: "PUBLISHED" }, { name: "ARCHIVED" }] },
  { kind: "INPUT_OBJECT", name: "UserFilter", inputFields: [
    { name: "username", type: named("INPUT_OBJECT", "StringFilter") },
    { name: "status", type: named("ENUM", "PostStatus") },
    { name: "or", type: list(named("INPUT_OBJECT", "UserFilter")) },
  ] },
  { kind: "INPUT_OBJECT", name: "StringFilter", inputFields: [
    { name: "equalTo", type: scalar("String") },
    { name: "includesInsensitive", type: scalar("String") },
  ] },
  { kind: "INTERFACE", name: "Item", fields: [], possibleTypes: [{ name: "User" }, { name: "Post" }] },
  { kind: "OBJECT", name: "Mutation", fields: [
    { name: "createUser", args: [{ name: "username", type: nonNull(scalar("String")) }], type: object("User") },
  ] },
];

const types = new Map<string, SchemaType>(SCHEMA.map((t) => [t.name, t]));
const roots: Roots = { query: "Query", mutation: "Mutation", subscription: null };

// `|` marks the caret. Returns the suggestion labels offered there.
function labelsAt(text: string) {
  const cursor = text.indexOf("|");
  const source = text.replace("|", "");
  return engine.suggestionsFor(engine.completionContext(source, cursor, types, roots), types).map((s) => s.label);
}

test("offers root fields and nested selections", () => {
  assert.ok(labelsAt("{ |").includes("allUsers"));
  assert.deepEqual(labelsAt("{ allU|"), ["allUsers"]);
  assert.ok(labelsAt("{ allUsers { nodes { |").includes("username"));
  assert.ok(labelsAt("{ allUsers { nodes { |").includes("postsByAuthorId"));
});

test("follows aliases and inline fragments", () => {
  assert.ok(labelsAt("{ x: allUsers { nodes { |").includes("username"));
  assert.ok(labelsAt("{ allUsers { nodes { ... on User { |").includes("nodeId"));
});

test("completes argument names and enum values", () => {
  assert.deepEqual(labelsAt("{ allUsers(|").sort(), ["after", "first"]);
  assert.deepEqual(labelsAt("{ postsWithStatus(status: |").sort(), ["ARCHIVED", "DRAFT", "PUBLISHED"]);
  assert.deepEqual(labelsAt("{ postsWithStatus(status: PUB|"), ["PUBLISHED"]);
});

test("completes variables after $", () => {
  assert.deepEqual(labelsAt("query Q($user: Int, $after: String) { allUsers(first: $|").sort(), ["after", "user"]);
});

test("the operation keyword picks the root type", () => {
  assert.deepEqual(labelsAt("mutation { |"), ["createUser", "__typename"]);
  assert.ok(!labelsAt("mutation { |").includes("allUsers"));
  assert.deepEqual(labelsAt("mutation { createUser(|"), ["username"]);
  assert.ok(labelsAt("{ |").includes("allUsers"));
});

test("a missing operation root offers nothing", () => {
  const noSubscriptions = { query: "Query", mutation: "Mutation", subscription: null };
  const context = engine.completionContext("subscription { |", 15, types, noSubscriptions);
  assert.deepEqual(engine.suggestionsFor(context, types), []);
});

test("formatQuery puts each selection on its own indented line", () => {
  assert.equal(
    engine.formatQuery("{allUsers(first:5){nodes{username}}}"),
    "{\n  allUsers(first:5) {\n    nodes {\n      username\n    }\n  }\n}",
  );
});

const decode = (html: string) =>
  html
    .replace(/<[^>]+>/g, "")
    .replace(/&lt;/g, "<")
    .replace(/&gt;/g, ">")
    .replace(/&quot;/g, '"')
    .replace(/&amp;/g, "&");

test("highlighting keeps the text exactly, so the overlay lines up", () => {
  const samples = [
    'query Q($id: ID!) { allUsers(first: 2) { nodes { a: username ...F } } } # note',
    'mutation { createUser(username: "<b>&") { nodeId } }',
    "{\n  allPosts { nodes { ... on Post { headline @skip(if: true) } } }\n}\n",
  ];
  for (const sample of samples) {
    assert.equal(decode(engine.highlightGraphQL(sample)), sample);
  }
});

test("highlighting marks each kind of GraphQL token", () => {
  const html = engine.highlightGraphQL("query Q { a: b(x: 1) { ...F } }");
  for (const cls of ["tok-keyword", "tok-alias", "tok-arg", "tok-fragment", "tok-field"]) {
    assert.ok(html.includes(cls), `missing ${cls}`);
  }
  assert.ok(engine.highlightGraphQL('"<b>"').includes("&lt;b&gt;"), "strings are escaped");
});

test("JSON responses are highlighted by token kind", () => {
  const html = engine.highlightJson('{"a": 1, "b": "x", "c": null}');
  for (const cls of ["tok-key", "tok-number", "tok-keyword", "tok-string"]) {
    assert.ok(html.includes(cls), `missing ${cls}`);
  }
});

test("field details keep list and non-null wrappers", () => {
  const details = Object.fromEntries(
    engine.suggestionsFor({ kind: "fields", typeName: "User", prefix: "" }, types).map((s) => [s.label, s.detail]),
  );
  assert.equal(details.tags, "[String]");
  assert.equal(details.username, "String!");
});

test("hovering a field returns its type and description", () => {
  const text = "{ allUsers(first: 1) { nodes { username } } }";
  const info = engine.fieldAt(text, text.indexOf("username") + 3, types, roots);
  assert.deepEqual(info, { name: "username", parent: "User", type: "String!", description: "Login name." });

  const root = engine.fieldAt(text, text.indexOf("allUsers") + 2, types, roots);
  assert.equal(root?.name, "allUsers");
  assert.equal(root?.type, "UsersConnection!");
});

test("operationsOf lists each top-level operation with its type and name", () => {
  const ops = engine.operationsOf;
  assert.deepEqual(ops("query A { x } mutation B { y }"), [
    { type: "query", name: "A" },
    { type: "mutation", name: "B" },
  ]);
  assert.deepEqual(ops("{ x }"), [{ type: "query", name: null }]);
  assert.deepEqual(ops("query Q($v: In = {a: 1}) { x }"), [{ type: "query", name: "Q" }]);
  assert.deepEqual(ops("fragment F on User { id } query { x }"), [{ type: "query", name: null }]);
  assert.deepEqual(ops("subscription S { y }"), [{ type: "subscription", name: "S" }]);
});

test("operationSource sends one operation with only the fragments it uses", () => {
  const text = "query A { ...F } fragment F on User { id } fragment Unused on User { email } query B { x }";
  const [first, second] = engine.definitionsOf(text).operations;
  assert.equal(engine.operationSource(text, first), "query A { ...F }\n\nfragment F on User { id }");
  assert.equal(engine.operationSource(text, second), "query B { x }");
});

test("operationSource isolates an anonymous operation in a multi-operation document", () => {
  const text = "{ allUsers { totalCount } }\nsubscription { userChanged { table } }";
  const [anonymous, subscription] = engine.definitionsOf(text).operations;
  assert.equal(engine.operationSource(text, anonymous), "{ allUsers { totalCount } }");
  assert.equal(engine.operationSource(text, subscription), "subscription { userChanged { table } }");
});

test("hovering an argument returns its type and owner; whitespace, types and values return nothing", () => {
  const text = "{ allUsers(first: 1) { nodes { username } } }";
  assert.deepEqual(engine.fieldAt(text, text.indexOf("first") + 2, types, roots), {
    name: "first",
    parent: "allUsers",
    type: "Int",
    description: "",
    argument: true,
  });
  assert.equal(engine.fieldAt(text, text.indexOf("first") - 1, types, roots), null);
  assert.equal(engine.fieldAt(text, 0, types, roots), null);
  assert.equal(engine.fieldAt(text, text.indexOf("1"), types, roots), null);
});

test("hovering an input object field returns its type", () => {
  const text = "{ searchUsers(filter: { username: { } }) { nodes { username } } }";
  const info = engine.fieldAt(text, text.indexOf("username") + 2, types, roots);
  assert.deepEqual(info, { name: "username", parent: "UserFilter", type: "StringFilter", description: "", argument: true });
});

test("hovering a variable returns its declared type, at the declaration or a use", () => {
  const text = 'query Q($user: Int!, $tags: [String!] = ["a"]) { userById(id: $user) { username } }';
  assert.deepEqual(engine.variableAt(text, text.indexOf("$user") + 2), { name: "$user", type: "Int!" });
  assert.deepEqual(engine.variableAt(text, text.lastIndexOf("$user") + 1), { name: "$user", type: "Int!" });
  assert.deepEqual(engine.variableAt(text, text.indexOf("$tags") + 1), { name: "$tags", type: "[String!]" });
  assert.equal(engine.variableAt(text, text.indexOf("username")), null);
  assert.equal(engine.variableAt("{ userById(id: $missing) { username } }", 22), null);
});

test("after `... on` the types of the parent interface come first", () => {
  assert.deepEqual(labelsAt("{ items { ... on |").slice(0, 2), ["Post", "User"]);
  assert.ok(labelsAt("{ items { ... on Po|").includes("Post"));
});

test("a fragment's type is completed in its header", () => {
  assert.ok(labelsAt("fragment F on Po|").includes("Post"));
  assert.ok(labelsAt("fragment F on |").includes("User"));
});

test("fields inside a typed inline fragment come from that type", () => {
  assert.ok(labelsAt("{ items { ... on Post { |").includes("headline"));
});

test("Enter keeps the current indentation and indents once after an opening brace", () => {
  const indented = "{\n  allUsers {\n    nodes";
  const end = indented.length;
  assert.deepEqual(engine.newlineWithIndent(indented, end, end), {
    text: "{\n  allUsers {\n    nodes\n    ",
    caret: end + 5,
  });
  const opened = "{\n  allUsers {";
  assert.equal(engine.newlineWithIndent(opened, opened.length, opened.length).text, "{\n  allUsers {\n    ");
});

test("typing a closing brace moves it to the indentation of its opening line", () => {
  const text = "{\n  nodes {\n      username\n      ";
  assert.deepEqual(engine.insertClosingBrace(text, text.length, text.length), {
    text: "{\n  nodes {\n      username\n  }",
    caret: "{\n  nodes {\n      username\n  }".length,
  });
  const inline = "{ nodes ";
  assert.equal(engine.insertClosingBrace(inline, inline.length, inline.length).text, "{ nodes }");
});

test("argument lists complete argument names, input fields at any depth, and enum values", () => {
  assert.ok(labelsAt("{ searchUsers(|) { nodes { username } } }").includes("filter"));
  assert.ok(labelsAt("{ searchUsers(filter: { |) }").includes("username"));
  assert.deepEqual(labelsAt("{ searchUsers(filter: { username: { |) }").sort(), ["equalTo", "includesInsensitive"]);
  assert.ok(labelsAt("{ searchUsers(filter: { or: [ { |) }").includes("status"));
  assert.ok(labelsAt("{ searchUsers(filter: { status: |) }").includes("DRAFT"));
  assert.ok(labelsAt("{ searchUsers(filter: { username: { equalTo: \"x\" }, |) }").includes("or"));
});

// Returns the problems as `[text under the problem, message]` pairs.
function problemsOf(text: string) {
  return engine.validateQuery(text, types, roots).map((p) => [text.slice(p.start, p.end), p.message]);
}

test("a valid document has no problems", () => {
  const text = `fragment U on User { username }
    query Q($id: Int!) { __typename userById(id: $id) { ...U } allUsers(first: 5) { nodes { nodeId } totalCount } }`;
  assert.deepEqual(problemsOf(text), []);
});

test("reports unknown fields at the field name", () => {
  assert.deepEqual(problemsOf("{ allUsers { nodes { usrname } } }"), [
    ["usrname", 'Cannot query field "usrname" on type "User".'],
  ]);
});

test("reports unknown and missing arguments", () => {
  assert.deepEqual(problemsOf("{ userById { nodeId } allUsers(sort: 1) { totalCount } }"), [
    ["userById", 'Field "userById" argument "id" of type "Int!" is required, but it is not provided.'],
    ["sort", 'Unknown argument "sort" on field "Query.allUsers".'],
  ]);
});

test("reports selections that are missing or not allowed", () => {
  assert.deepEqual(problemsOf("{ allUsers { nodes } userById(id: 1) { nodeId { x } } }"), [
    ["nodes", 'Field "nodes" of type "[User!]!" must have a selection of subfields.'],
    ["nodeId", 'Field "nodeId" must not have a selection since type "ID!" has no subfields.'],
  ]);
});

test("reports unknown types and fragments, and keeps earlier problems when a query is half typed", () => {
  assert.deepEqual(problemsOf("{ items { ... on Robot { id } } ...Missing }"), [
    ["Robot", 'Unknown type "Robot".'],
    ["Missing", 'Unknown fragment "Missing".'],
  ]);
  assert.deepEqual(problemsOf("query ($file: Upload, $ids: [Int!] = [1]) { __typename }"), [
    ["Upload", 'Unknown type "Upload".'],
  ]);
  assert.deepEqual(problemsOf("{ allUsers { nodes { usrname } } } query { allUsers { nodes { username"), [
    ["usrname", 'Cannot query field "usrname" on type "User".'],
  ]);
});

test("highlighting marks problem ranges without changing the text", () => {
  const text = "{ usrname }";
  const html = engine.highlightGraphQL(text, [{ start: 2, end: 9, message: "" }]);
  assert.match(html, /<span class="tok-field problem">usrname<\/span>/);
  assert.equal(html.replace(/<[^>]+>/g, ""), text);
});
