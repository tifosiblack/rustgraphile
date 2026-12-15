// Compares two printed GraphQL schemas by type and field names.
// Usage: node compare.mjs <expected.graphql> <actual.graphql>
//
// Reports types and fields present on one side only, field types that differ, field arguments
// that are missing, extra or typed differently, and interfaces implemented on one side only. It does not
// judge behaviour: the query corpus and response diffs are separate steps.

import { readFileSync } from "node:fs";
import {
  buildASTSchema,
  isEnumType,
  isInputObjectType,
  isInterfaceType,
  isObjectType,
  isUnionType,
  parse,
  print,
} from "graphql";

const [expectedPath, actualPath] = process.argv.slice(2);
if (!expectedPath || !actualPath) {
  console.error("usage: node compare.mjs <expected.graphql> <actual.graphql>");
  process.exit(2);
}

// The printed type, followed by ` = <default>` when the argument or input field has a default.
function typeWithDefault(def) {
  const value = def.astNode?.defaultValue;
  return value ? `${def.type} = ${print(value)}` : String(def.type);
}

// Maps each named type to its fields: field name -> printed type (enum values and union members
// use an empty string). Field arguments are listed as `field(arg)` entries, and implemented
// interfaces as `implements <Interface>` entries.
function describe(path) {
  const schema = buildASTSchema(parse(readFileSync(path, "utf8")), { assumeValidSDL: true });
  const types = new Map();
  for (const [name, type] of Object.entries(schema.getTypeMap())) {
    if (name.startsWith("__")) continue;
    const fields = new Map();
    if (isObjectType(type) || isInterfaceType(type) || isInputObjectType(type)) {
      for (const [field, def] of Object.entries(type.getFields())) {
        fields.set(field, typeWithDefault(def));
        for (const arg of def.args ?? []) fields.set(`${field}(${arg.name})`, typeWithDefault(arg));
      }
      for (const iface of type.getInterfaces?.() ?? []) fields.set(`implements ${iface.name}`, "");
    } else if (isEnumType(type)) {
      for (const value of type.getValues()) fields.set(value.name, "");
    } else if (isUnionType(type)) {
      for (const member of type.getTypes()) fields.set(member.name, "");
    }
    types.set(name, fields);
  }
  return types;
}

const expected = describe(expectedPath);
const actual = describe(actualPath);

const onlyExpected = [...expected.keys()].filter((t) => !actual.has(t));
const onlyActual = [...actual.keys()].filter((t) => !expected.has(t));
const shared = [...expected.keys()].filter((t) => actual.has(t));

let fieldsMissing = 0;
let fieldsExtra = 0;
let typeMismatch = 0;
const details = [];
for (const name of shared) {
  const want = expected.get(name);
  const got = actual.get(name);
  for (const [field, wantType] of want) {
    if (!got.has(field)) {
      // Arguments of a missing field are not reported again.
      if (field.includes("(") && !got.has(field.slice(0, field.indexOf("(")))) continue;
      fieldsMissing++;
      details.push(`missing  ${name}.${field}`);
    } else if (wantType !== "" && wantType !== got.get(field)) {
      typeMismatch++;
      details.push(`type     ${name}.${field}: ${wantType} vs ${got.get(field)}`);
    }
  }
  for (const field of got.keys()) {
    if (!want.has(field)) {
      if (field.includes("(") && !want.has(field.slice(0, field.indexOf("(")))) continue;
      fieldsExtra++;
      details.push(`extra    ${name}.${field}`);
    }
  }
}

console.log(`types: ${expected.size} expected, ${actual.size} actual, ${shared.length} shared`);
console.log(`types only in PostGraphile (${onlyExpected.length}): ${onlyExpected.join(", ") || "-"}`);
console.log(`types only in Rustgraphile (${onlyActual.length}): ${onlyActual.join(", ") || "-"}`);
console.log(`fields missing: ${fieldsMissing}, extra: ${fieldsExtra}, type mismatches: ${typeMismatch}`);
for (const line of details) console.log(line);
