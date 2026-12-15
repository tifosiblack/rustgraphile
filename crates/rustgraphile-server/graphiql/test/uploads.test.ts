// Tests for file uploads in the query runner: which variables take a file, and the variables sent with them.
import { test } from "node:test";
import assert from "node:assert/strict";
import { uploadTargets, withFilePlaceholders } from "../src/uploads.ts";
import type { SchemaType, TypeKind, TypeRef } from "../src/schema.ts";

const named = (kind: TypeKind, name: string): TypeRef => ({ kind, name, ofType: null });
const nonNull = (ofType: TypeRef): TypeRef => ({ kind: "NON_NULL", name: null, ofType });
const list = (ofType: TypeRef): TypeRef => ({ kind: "LIST", name: null, ofType });
const input = (name: string, fields: [string, TypeRef][]): [string, SchemaType] => [
  name,
  { kind: "INPUT_OBJECT", name, inputFields: fields.map(([field, type]) => ({ name: field, type })) },
];

const binary = named("SCALAR", "Base64EncodedBinary");
const schema = (withUploads: boolean) =>
  new Map<string, SchemaType>([
    ...(withUploads ? [["Upload", { kind: "SCALAR", name: "Upload" }] as [string, SchemaType]] : []),
    input("CreateAttachmentInput", [
      ["clientMutationId", named("SCALAR", "String")],
      ["attachment", nonNull(named("INPUT_OBJECT", "AttachmentInput"))],
    ]),
    input("AttachmentInput", [
      ["name", nonNull(named("SCALAR", "String"))],
      ["content", binary],
      ["thumbnails", list(binary)],
    ]),
    input("AttachmentFilter", [
      ["content", named("INPUT_OBJECT", "Base64EncodedBinaryFilter")],
      ["and", list(nonNull(named("INPUT_OBJECT", "AttachmentFilter")))],
    ]),
    input("Base64EncodedBinaryFilter", [["equalTo", binary]]),
    input("AttachmentCondition", [["content", binary]]),
    input("TreeInput", [["file", binary], ["child", named("INPUT_OBJECT", "TreeInput")]]),
  ]);

test("an Upload variable takes a file, and running without it is refused", () => {
  const query = "mutation ($file: Upload, $name: String) { a }";
  assert.deepEqual(uploadTargets(query, schema(true)), [{ path: "file", required: true }]);
  assert.deepEqual(uploadTargets(query, schema(false)), []);
});

test("binary fields of a mutation input take a file when the schema declares Upload", () => {
  const query = "mutation ($input: CreateAttachmentInput!) { createAttachment(input: $input) { clientMutationId } }";
  assert.deepEqual(uploadTargets(query, schema(true)), [{ path: "input.attachment.content", required: false }]);
  assert.deepEqual(uploadTargets(query, schema(false)), []);
});

test("filters, conditions, lists and input cycles do not get a file picker", () => {
  const query = "query ($f: AttachmentFilter, $c: AttachmentCondition, $l: [CreateAttachmentInput], $t: TreeInput) { a }";
  assert.deepEqual(uploadTargets(query, schema(true)), [{ path: "t.file", required: false }]);
});

test("attached paths are null in the variables, which are otherwise kept", () => {
  const variables = { input: { attachment: { name: "logo", content: "cG5n" } }, other: 1 };
  assert.deepEqual(withFilePlaceholders(variables, ["input.attachment.content", "file"]), {
    input: { attachment: { name: "logo", content: null } },
    other: 1,
    file: null,
  });
  assert.deepEqual(withFilePlaceholders({ input: null }, ["input.attachment.content"]), {
    input: { attachment: { content: null } },
  });
  assert.equal(variables.input.attachment.content, "cG5n");
});
