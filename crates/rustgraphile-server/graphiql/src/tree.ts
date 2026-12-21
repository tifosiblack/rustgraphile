// Explorer tree: selection state and the operation text it produces. Pure logic; the DOM lives in app.ts.
import { namedType, selectableFields, tokenize, typeString, type Token } from "./engine.ts";
import type { Field, InputValue, OperationKind, Roots, TypeMap, TypeRef } from "./schema.ts";

const SEPARATOR = "/";
const KINDS: OperationKind[] = ["query", "mutation", "subscription"];
const OPERATION_NAMES: Record<OperationKind, string> = { query: "Queries", mutation: "Mutations", subscription: "Subscriptions" };

/**
 * Walks the selection sets of a document. `keys` holds the path of every field in it (e.g.
 * "allUsers/nodes/username"); `caretKey` is the path of the field at `cursor`, or of the field
 * whose selection set encloses it; `values` holds the top-level argument values of those fields,
 * by argumentKey. Fragments are not part of the tree.
 */
export function scanFields(
  text: string,
  cursor = -1,
): { keys: string[]; caretKey: string | null; values: Map<string, string> } {
  const tokens = tokenize(text);
  const frames: { name: string | null; skip: boolean }[] = []; // one per open brace; name is null for operations and inline fragments
  const keys = new Set<string>();
  const values = new Map<string, string>(); // argumentKey -> value, as written in the argument list
  let caretKey: string | null = null;
  let pending: string | null = null; // field whose selection set is about to open
  let lastField: { index: number; key: string } | null = null; // the field token just read, for its argument list
  let depth = 0; // parentheses: arguments and variable definitions
  let inFragment = false;
  for (let i = 0; i < tokens.length; i++) {
    const tok = tokens[i];
    if (cursor >= 0 && tok.at > cursor) break;
    const prev: Token | undefined = tokens[i - 1];
    const next: Token | undefined = tokens[i + 1];
    const innermost = frames[frames.length - 1];
    if (tok.t === "punct" && (tok.v === "(" || tok.v === ")")) {
      if (tok.v === "(" && depth === 0 && lastField && lastField.index === i - 1) {
        for (const [name, value] of readPairs(text, tok.at)) values.set(argumentKey(lastField.key, name), value);
      }
      depth += tok.v === "(" ? 1 : -1;
      continue;
    }
    if (depth > 0) continue;

    if (tok.t === "punct" && tok.v === "{") {
      frames.push({ name: pending, skip: innermost ? innermost.skip : inFragment });
      inFragment = false;
      pending = null;
    } else if (tok.t === "punct" && tok.v === "}") {
      frames.pop();
      pending = null;
    } else if (tok.t === "name" && frames.length === 0) {
      if (tok.v === "fragment") inFragment = true;
    } else if (tok.t === "name" && !innermost.skip && isFieldName(prev, next)) {
      const key = [...frames.map((f) => f.name).filter(Boolean), tok.v].join(SEPARATOR);
      if (!tok.v.startsWith("__") || tok.v === "__typename") keys.add(key);
      if (cursor >= 0 && cursor <= tok.at + tok.v.length) caretKey = key;
      pending = tok.v;
      lastField = { index: i, key };
    }
  }
  if (cursor >= 0 && caretKey === null && frames.length > 0 && !frames[frames.length - 1].skip) {
    const path = frames.map((f) => f.name).filter(Boolean);
    if (path.length) caretKey = path.join(SEPARATOR);
  }
  return { keys: [...keys], caretKey, values };
}

/**
 * The top-level `name: value` pairs of the argument list whose `(` or input object whose `{` is at
 * `open`, each value as written (trimmed). Nested lists and objects stay whole; strings may contain commas and parentheses.
 */
function readPairs(text: string, open: number): Map<string, string> {
  const values = new Map<string, string>();
  let depth = 0;
  let name: string | null = null;
  let start = 0;
  const finish = (end: number) => {
    const value = name === null ? "" : text.slice(start, end).trim();
    if (name !== null && value) values.set(name, value);
    name = null;
  };
  for (let i = open; i < text.length; i++) {
    const ch = text[i];
    if (ch === '"') {
      i = skipString(text, i);
    } else if (ch === "(" || ch === "[" || ch === "{") {
      depth++;
    } else if (ch === ")" || ch === "]" || ch === "}") {
      depth--;
      if (depth === 0) {
        finish(i);
        break;
      }
    } else if (depth === 1 && ch === ",") {
      finish(i);
    } else if (depth === 1 && name === null) {
      const named = /([_A-Za-z][_A-Za-z0-9]*)\s*:/y;
      named.lastIndex = i;
      const match = named.exec(text);
      if (match) {
        name = match[1];
        start = i + match[0].length;
        i = start - 1;
      }
    }
  }
  return values;
}

/** The index of the closing quote of the string literal starting at `from` (or the end of the text). */
function skipString(text: string, from: number): number {
  if (text.startsWith('"""', from)) {
    const end = text.indexOf('"""', from + 3);
    return end < 0 ? text.length : end + 2;
  }
  let j = from + 1;
  while (j < text.length && text[j] !== '"') {
    if (text[j] === "\\") j++;
    j++;
  }
  return j;
}

/** A name is a field unless it follows `...`, `on` or `@`, or is an alias (followed by `:`). */
function isFieldName(prev: Token | undefined, next: Token | undefined): boolean {
  if (prev && prev.t === "punct" && (prev.v === "..." || prev.v === "@")) return false;
  if (prev && prev.t === "name" && prev.v === "on") return false;
  return !(next && next.t === "punct" && next.v === ":");
}

/** A tree key is the field path from the root, e.g. "allUsers/nodes/username". */
export function ancestorKeys(key: string): string[] {
  const parts = key.split(SEPARATOR);
  return parts.map((_, i) => parts.slice(0, i + 1).join(SEPARATOR));
}

/**
 * Returns a new selection with `key` checked or unchecked. Checking a field also checks its
 * ancestors; unchecking it also unchecks everything below it.
 */
export function toggleSelection(selected: Iterable<string>, key: string, checked: boolean): Set<string> {
  const next = new Set(selected);
  if (checked) {
    for (const k of ancestorKeys(key)) next.add(k);
  } else {
    for (const k of [...next]) {
      if (k === key || k.startsWith(key + SEPARATOR)) next.delete(k);
    }
  }
  return next;
}

/** Whether the field's type has sub-fields that can be selected. */
export function hasChildren(types: TypeMap, field: Field): boolean {
  return selectableFields(types, namedType(field.type)).length > 0;
}

/** The key of one argument of a tree field, e.g. "allUsers(first)". Its value is kept beside the selection. */
export function argumentKey(key: string, name: string): string {
  return key + "(" + name + ")";
}

/** Arguments that must be supplied: non-null with no default. Without a value they become operation variables. */
function isRequired(arg: InputValue): boolean {
  return Boolean(arg.type && arg.type.kind === "NON_NULL" && arg.defaultValue == null);
}

/** The enum values an argument takes, and whether it takes a list of them. Null for other types. */
export function enumArgument(types: TypeMap, arg: InputValue): { values: string[]; multiple: boolean } | null {
  let ref: TypeRef | null | undefined = arg.type;
  let multiple = false;
  if (ref && ref.kind === "NON_NULL") ref = ref.ofType;
  if (ref && ref.kind === "LIST") {
    multiple = true;
    ref = ref.ofType;
    if (ref && ref.kind === "NON_NULL") ref = ref.ofType;
  }
  const type = ref && ref.name ? types.get(ref.name) : undefined;
  if (!type || type.kind !== "ENUM") return null;
  return { values: (type.enumValues || []).map((value) => value.name), multiple };
}

/** The items of a list literal such as `[A, B]`, or the single item of a plain value. Items may be objects. */
export function listItems(value: string): string[] {
  const trimmed = value.trim();
  const inner = trimmed.startsWith("[") && trimmed.endsWith("]") ? trimmed.slice(1, -1) : trimmed;
  const items: string[] = [];
  let depth = 0;
  let start = 0;
  for (let i = 0; i < inner.length; i++) {
    const ch = inner[i];
    if (ch === '"') {
      i = skipString(inner, i);
    } else if (ch === "(" || ch === "[" || ch === "{") {
      depth++;
    } else if (ch === ")" || ch === "]" || ch === "}") {
      depth--;
    } else if (ch === "," && depth === 0) {
      items.push(inner.slice(start, i));
      start = i + 1;
    }
  }
  items.push(inner.slice(start));
  return items.map((item) => item.trim()).filter(Boolean);
}

/** The fields of an input object literal such as `{ a: 1, b: "x" }`, each value as written. Empty text has none; null when not an object. */
export function objectFields(value: string): Map<string, string> | null {
  const trimmed = value.trim();
  if (trimmed === "") return new Map();
  if (!trimmed.startsWith("{") || !trimmed.endsWith("}")) return null;
  return readPairs(trimmed, 0);
}

/** An input object literal from its fields; fields with an empty value are left out. */
export function objectLiteral(fields: Map<string, string>): string {
  const pairs = [...fields].filter(([, value]) => value).map(([name, value]) => `${name}: ${value}`);
  return "{" + pairs.join(", ") + "}";
}

/** A list literal from its items; items with an empty value are left out. */
export function listLiteral(items: string[]): string {
  return "[" + items.filter(Boolean).join(", ") + "]";
}

function childKeys(selected: Iterable<string>, key: string): string[] {
  const depth = key.split(SEPARATOR).length + 1;
  return [...selected]
    .filter((k) => k.startsWith(key + SEPARATOR) && k.split(SEPARATOR).length === depth)
    .map((k) => k.split(SEPARATOR).pop() ?? "")
    .sort();
}

/**
 * Builds the text of one selected field and its selected children. An argument with a value is
 * written as given; a required argument without one is written as a variable (`$name`), collected
 * into `variables` so the caller can declare it.
 */
function fieldText(
  types: TypeMap,
  selected: Set<string>,
  argValues: Map<string, string>,
  parentType: string,
  key: string,
  indent: number,
  variables: Map<string, string>,
): string | null {
  const name = key.split(SEPARATOR).pop() ?? "";
  const field = selectableFields(types, parentType).find((f) => f.name === name);
  if (!field) return null;
  const pad = "  ".repeat(indent);
  const args = (field.args || []).flatMap((arg) => {
    const value = argValues.get(argumentKey(key, arg.name));
    if (value) {
      declareVariables(types, value, arg.type, variables);
      return [`${arg.name}: ${value}`];
    }
    if (!isRequired(arg)) return [];
    const variable = uniqueVariable(variables, arg.name, typeString(arg.type));
    return [`${arg.name}: $${variable}`];
  });
  const head = pad + name + (args.length ? `(${args.join(", ")})` : "");

  const returnsType = namedType(field.type) ?? "";
  const children = childKeys(selected, key)
    .map((child) => fieldText(types, selected, argValues, returnsType, key + SEPARATOR + child, indent + 1, variables))
    .filter((child): child is string => child !== null);
  if (children.length === 0 && hasChildren(types, field)) {
    children.push(pad + "  __typename");
  }
  if (children.length === 0) return head;
  return `${head} {\n${children.join("\n")}\n${pad}}`;
}

/**
 * Declares the `$name` variables of an argument value, each typed by the input position it fills: the argument
 * itself, a list item, or an input object field. The first declaration of a name wins.
 */
function declareVariables(types: TypeMap, value: string, ref: TypeRef, variables: Map<string, string>) {
  const variable = /^\$([_A-Za-z][_A-Za-z0-9]*)$/.exec(value);
  if (variable) {
    if (!variables.has(variable[1])) variables.set(variable[1], typeString(ref));
    return;
  }
  const bare = ref.kind === "NON_NULL" && ref.ofType ? ref.ofType : ref;
  if (bare.kind === "LIST" && bare.ofType) {
    for (const item of listItems(value)) declareVariables(types, item, bare.ofType, variables);
  } else if (bare.name && types.get(bare.name)?.kind === "INPUT_OBJECT") {
    const inputFields = types.get(bare.name)?.inputFields || [];
    for (const [name, fieldValue] of objectFields(value) || []) {
      const field = inputFields.find((f) => f.name === name);
      if (field) declareVariables(types, fieldValue, field.type, variables);
    }
  }
}

/** Returns a variable name not yet used in this operation; reuses it when the type matches. */
function uniqueVariable(variables: Map<string, string>, base: string, type: string): string {
  let name = base;
  for (let n = 2; variables.has(name) && variables.get(name) !== type; n++) {
    name = base + n;
  }
  variables.set(name, type);
  return name;
}

/**
 * The document for the current selection: one operation per kind that has selected root fields.
 * Returns the text and the variables it declares (name and type), for the Variables panel.
 */
export function buildDocument(
  types: TypeMap,
  roots: Roots,
  selected: Set<string>,
  argValues: Map<string, string> = new Map(),
): { text: string; variables: { name: string; type: string }[] } {
  const sections: { kind: OperationKind; lines: string[]; variables: { name: string; type: string }[] }[] = [];
  for (const kind of KINDS) {
    const rootName = roots[kind];
    if (!rootName) continue;
    const variables = new Map<string, string>();
    // A root __typename is not offered: root keys are shared by every operation kind, so it would be written into all of them.
    const rootKeys = [...selected].filter((k) => !k.includes(SEPARATOR) && k !== "__typename").sort();
    const lines = rootKeys
      .map((key) => fieldText(types, selected, argValues, rootName, key, 1, variables))
      .filter((line): line is string => line !== null);
    if (lines.length) {
      sections.push({ kind, lines, variables: [...variables].map(([name, type]) => ({ name, type })) });
    }
  }

  // Named operations only when several kinds are selected, so each can be picked in the Run menu.
  const named = sections.length > 1;
  const text = sections
    .map(({ kind, lines, variables }) => {
      const name = named ? OPERATION_NAMES[kind] : "";
      const declared = variables.length ? "(" + variables.map((v) => `$${v.name}: ${v.type}`).join(", ") + ")" : "";
      return `${kind}${name ? " " + name : ""}${declared} {\n${lines.join("\n")}\n}`;
    })
    .join("\n\n");
  const allVariables = new Map<string, { name: string; type: string }>();
  for (const section of sections) {
    for (const v of section.variables) if (!allVariables.has(v.name)) allVariables.set(v.name, v);
  }
  return { text, variables: [...allVariables.values()] };
}

