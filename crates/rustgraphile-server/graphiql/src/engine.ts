/* GraphiQL engine: pure functions for tokenizing, completion, formatting and
   highlighting. No DOM access, so it can be tested outside the browser. */

import type { Field, InputValue, OperationKind, Roots, SchemaType, TypeKind, TypeMap, TypeRef } from "./schema.ts";

export type NameToken = { t: "name"; v: string; at: number };
export type Token =
  | NameToken
  | { t: "punct"; v: string; at: number }
  | { t: "str" | "num"; v?: undefined; at: number };

/** A problem in the query: `start`..`end` is the span of the name it concerns. */
export interface Problem {
  start: number;
  end: number;
  message: string;
}

/** What the caret expects next. `typeName` is the type whose members are offered, when there is one. */
export interface Context {
  kind: "fields" | "args" | "inputFields" | "values" | "variables" | "types" | "none";
  prefix: string;
  typeName?: string | null;
  fieldName?: string | null;
  parentType?: string | null;
  names?: string[];
}

export interface Suggestion {
  label: string;
  detail: string;
  description?: string | null;
}

export interface FieldInfo {
  name: string;
  parent: string;
  type: string;
  description: string;
  /** True for a field argument or input-object field, which `parent` names as its owner. */
  argument?: boolean;
}

const PUNCTUATORS = ["...", "{", "}", "(", ")", "[", "]", ":", "=", "$", "@", "!", "|", "&"];
const OPERATION_KEYWORDS: readonly string[] = ["query", "mutation", "subscription"];
const KEYWORDS = new Set(["query", "mutation", "subscription", "fragment", "on", "true", "false", "null"]);

function isOperationKind(v: string | undefined): v is OperationKind {
  return v !== undefined && OPERATION_KEYWORDS.includes(v);
}

function tokenize(text: string): Token[] {
  const tokens: Token[] = [];
  let i = 0;
  while (i < text.length) {
    const at = i;
    const c = text[i];
    if (c === "#") {
      while (i < text.length && text[i] !== "\n") i++;
    } else if (/[\s,\uFEFF]/.test(c)) {
      i++;
    } else if (c === '"') {
      i++;
      while (i < text.length && text[i] !== '"') i += text[i] === "\\" ? 2 : 1;
      i++;
      tokens.push({ t: "str", at });
    } else if (/[A-Za-z_]/.test(c)) {
      const start = i;
      while (i < text.length && /[A-Za-z0-9_]/.test(text[i])) i++;
      tokens.push({ t: "name", v: text.slice(start, i), at });
    } else if (/[-0-9]/.test(c)) {
      while (i < text.length && /[-+.eE0-9]/.test(text[i])) i++;
      tokens.push({ t: "num", at });
    } else {
      const p = PUNCTUATORS.find((x) => text.startsWith(x, i));
      if (p) {
        tokens.push({ t: "punct", v: p, at });
        i += p.length;
      } else {
        i++;
      }
    }
  }
  return tokens;
}

function namedType(ref: TypeRef | null | undefined): string | null {
  let r = ref;
  while (r && !r.name && r.ofType) r = r.ofType;
  return r ? r.name : null;
}

/** Renders a type reference the way GraphQL writes it, e.g. `[String]!`. */
function typeString(ref: TypeRef | null | undefined): string {
  if (!ref) return "";
  if (ref.kind === "NON_NULL") return typeString(ref.ofType) + "!";
  if (ref.kind === "LIST") return "[" + typeString(ref.ofType) + "]";
  return ref.name || "";
}

/** The introspection field every object, interface and union type has. It is not in the schema's field list. */
export const TYPENAME_FIELD: Field = {
  name: "__typename",
  description: "The name of the type the value belongs to.",
  args: [],
  type: { kind: "NON_NULL", name: null, ofType: { kind: "SCALAR", name: "String", ofType: null } },
};

/** The fields a selection of `typeName` can name: its schema fields, plus `__typename` on composite types. */
export function selectableFields(types: TypeMap, typeName: string | null | undefined): Field[] {
  const type = types.get(typeName ?? "");
  if (!type) return [];
  const composite = type.kind === "OBJECT" || type.kind === "INTERFACE" || type.kind === "UNION";
  if (!composite) return type.fields || [];
  return [...(type.fields || []), TYPENAME_FIELD];
}

/**
 * The field whose name covers `index` in `text`, resolved through the selection it sits in.
 * Returns null for anything that is not a field (arguments, types, keywords).
 */
function fieldAt(text: string, index: number, types: TypeMap, roots: Roots): FieldInfo | null {
  const word = /[_A-Za-z0-9]/;
  if (!word.test(text[index] || "")) return null;
  let start = index;
  let end = index;
  while (start > 0 && word.test(text[start - 1])) start--;
  while (end < text.length && word.test(text[end])) end++;
  if (start === end) return null;
  const name = text.slice(start, end);
  const context = completionContext(text, end, types, roots);
  if (context.kind === "args" && context.typeName && context.fieldName) {
    const owner = findField(types, context.typeName, context.fieldName);
    const arg = owner && owner.args ? owner.args.find((a) => a.name === name) : undefined;
    if (!owner || !arg) return null;
    return {
      name: arg.name,
      parent: owner.name,
      type: typeString(arg.type),
      description: arg.description || "",
      argument: true,
    };
  }
  if (context.kind === "inputFields" && context.typeName) {
    const parent = types.get(context.typeName);
    const input = parent && parent.inputFields ? parent.inputFields.find((f) => f.name === name) : undefined;
    if (!parent || !input) return null;
    return {
      name: input.name,
      parent: parent.name,
      type: typeString(input.type),
      description: input.description || "",
      argument: true,
    };
  }
  if (context.kind !== "fields" || !context.typeName) return null;
  const parent = types.get(context.typeName);
  const field = selectableFields(types, context.typeName).find((f) => f.name === name);
  if (!parent || !field) return null;
  return {
    name: field.name,
    parent: parent.name,
    type: typeString(field.type),
    description: field.description || "",
  };
}

function findField(types: TypeMap, typeName: string, fieldName: string): Field | undefined {
  const type = types.get(typeName);
  return type && type.fields ? type.fields.find((f) => f.name === fieldName) : undefined;
}

export interface VariableInfo {
  name: string;
  type: string;
}

/**
 * The declared type of the `$variable` under `index`, read from the variable list of the operation
 * that contains it. Null when the caret is not on a variable or the operation does not declare it.
 */
function variableAt(text: string, index: number): VariableInfo | null {
  const word = /[_A-Za-z0-9]/;
  let start = index;
  if (text[index] === "$") start = index + 1;
  else while (start > 0 && word.test(text[start - 1])) start--;
  if (text[start - 1] !== "$") return null;
  let end = start;
  while (end < text.length && word.test(text[end])) end++;
  const name = text.slice(start, end);
  if (!name) return null;

  const { operations } = definitionsOf(text);
  const operation = operations.find((op) => index >= op.start && index < (op.end ?? text.length));
  if (!operation) return null;
  const operationText = text.slice(operation.start, operation.end ?? text.length);
  const header = variableList(operationText);
  const declared = new RegExp("\\$" + name + "\\s*:\\s*([^,)=@]+)").exec(header);
  if (!declared) return null;
  return { name: "$" + name, type: declared[1].replace(/\s+/g, " ").trim() };
}

/** The text between the parentheses that follow the operation keyword and name, or "" without any. */
function variableList(operationText: string): string {
  const open = operationText.indexOf("(");
  if (open < 0) return "";
  let depth = 0;
  for (let i = open; i < operationText.length; i++) {
    if (operationText[i] === "(") depth++;
    else if (operationText[i] === ")" && --depth === 0) return operationText.slice(open + 1, i);
  }
  return "";
}

/** A selection or argument list being read: the type it selects from, and for argument lists the field. */
interface SelectionFrame {
  typeName: string | null;
}

/** One brace or bracket inside an argument list. `args` is set on the outermost frame only. */
interface InputFrame {
  typeName?: string | null;
  list?: boolean;
  args?: InputValue[];
  key?: string | null;
}

/** An argument list (or variable list) being read. `nested` lists are skipped entirely. */
interface ParenFrame {
  owner: string | null;
  parentType: string | null;
  nested: boolean;
  frames: InputFrame[];
}

/** The input fields a frame accepts: the arguments of a field, or the fields of an input object. */
function inputDefs(frame: InputFrame, types: TypeMap): InputValue[] {
  if (frame.args) return frame.args;
  const type = frame.typeName ? types.get(frame.typeName) : null;
  return (type && type.inputFields) || [];
}

/**
 * Follows the braces and brackets of one argument list, so the context knows which input object or
 * list the caret is in. A frame's `key` is the field whose value is being written, once its `:` is seen.
 */
function trackInput(paren: ParenFrame, tok: Token, next: Token | undefined, types: TypeMap): void {
  const frames = paren.frames;
  const current = frames[frames.length - 1];
  if (tok.t === "name" && next && next.t === "punct" && next.v === ":") {
    current.key = tok.v;
  } else if (tok.t === "punct" && (tok.v === "{" || tok.v === "[")) {
    const def = current.key ? inputDefs(current, types).find((d) => d.name === current.key) : null;
    const typeName = def ? namedType(def.type) : current.list ? current.typeName : null;
    frames.push({ typeName, list: tok.v === "[" });
    current.key = null;
  } else if (tok.t === "punct" && (tok.v === "}" || tok.v === "]")) {
    if (frames.length > 1) frames.pop();
  }
}

/**
 * Works out what the caret is at, from the schema types.
 * `roots` maps "query" | "mutation" | "subscription" to type names.
 * kind: "fields" | "args" | "inputFields" | "values" | "variables" | "types" | "none"
 */
function completionContext(text: string, cursor: number, types: TypeMap, roots: Roots): Context {
  const before = text.slice(0, cursor);
  const prefixMatch = /[A-Za-z_][A-Za-z0-9_]*$/.exec(before);
  const prefix = prefixMatch ? prefixMatch[0] : "";
  const tokens = tokenize(prefixMatch ? before.slice(0, prefixMatch.index) : before);

  const fieldOf = (typeName: string | null | undefined, name: string): Field | undefined => {
    const type = types.get(typeName ?? "");
    return type && type.fields ? type.fields.find((f) => f.name === name) : undefined;
  };

  const stack: SelectionFrame[] = []; // selection frames: { typeName }
  const parens: ParenFrame[] = []; // argument lists: { owner, parentType, nested, frames }; see trackInput
  let operation: OperationKind | null = null;
  let pendingField: string | null = null;
  let pendingType: string | null = null;
  let afterSpread = false;
  let afterOn = false;
  let afterColon = false;
  let fragmentHeader = false; // inside `fragment Name on Type`, before the `{`

  for (let i = 0; i < tokens.length; i++) {
    const tok = tokens[i];
    const next = tokens[i + 1];

    if (parens.length > 0) {
      const top = parens[parens.length - 1];
      if (tok.t === "punct" && tok.v === "(") parens.push({ owner: null, parentType: null, nested: true, frames: [] });
      else if (tok.t === "punct" && tok.v === ")") parens.pop();
      else if (!top.nested) trackInput(top, tok, next, types);
      continue;
    }

    if (tok.t === "name" && stack.length === 0 && isOperationKind(tok.v)) {
      operation = tok.v;
      continue;
    }

    if (tok.t === "name" && stack.length === 0) {
      // Outside a selection only fragment headers matter: `fragment Name on Type`.
      if (tok.v === "fragment") fragmentHeader = true;
      else if (fragmentHeader && tok.v === "on") afterOn = true;
      else if (afterOn) {
        afterOn = false;
        fragmentHeader = false;
      }
      continue;
    }

    if (tok.t === "punct") {
      if (tok.v === "(") {
        const parentType = stack.length ? stack[stack.length - 1].typeName : null;
        const field = pendingField ? fieldOf(parentType, pendingField) : undefined;
        parens.push({ owner: pendingField, parentType, nested: false, frames: [{ args: field ? field.args || [] : [] }] });
      } else if (tok.v === "{") {
        if (stack.length === 0) {
          stack.push({ typeName: roots[operation || "query"] || null });
        } else {
          const parent = stack[stack.length - 1].typeName;
          let typeName: string | null = null;
          if (pendingType) typeName = pendingType;
          else if (pendingField) {
            const field = fieldOf(parent, pendingField);
            typeName = field ? namedType(field.type) : null;
          }
          stack.push({ typeName });
        }
        pendingField = null;
        pendingType = null;
      } else if (tok.v === "}") {
        stack.pop();
        pendingField = null;
      } else if (tok.v === "...") {
        afterSpread = true;
        pendingField = null;
      } else if (tok.v === ":") {
        afterColon = true;
      }
      continue;
    }

    if (tok.t !== "name" || stack.length === 0) continue;

    if (afterOn) {
      pendingType = tok.v;
      afterOn = false;
      continue;
    }
    if (afterSpread) {
      afterSpread = false;
      if (tok.v === "on") afterOn = true;
      else pendingField = null; // named fragment spread, not a field
      continue;
    }
    if (afterColon) {
      afterColon = false;
      pendingField = tok.v; // the real field name after an alias
      continue;
    }
    if (next && next.t === "punct" && next.v === ":") continue; // alias
    pendingField = tok.v;
  }

  const last = tokens[tokens.length - 1];

  // After `... on` (or `fragment Name on`) the next name is a type. Inside a selection the types that
  // can appear are those of the parent interface or union, so they come first.
  if (afterOn && parens.length === 0) {
    const parentType = stack.length > 0 ? stack[stack.length - 1].typeName : null;
    return { kind: "types", parentType, prefix };
  }

  if (last && last.t === "punct" && last.v === "$") {
    const names = new Set<string>();
    for (const m of text.matchAll(/\$([A-Za-z_][A-Za-z0-9_]*)/g)) names.add(m[1]);
    return { kind: "variables", prefix, names: [...names] };
  }

  if (parens.length > 0) {
    const top = parens[parens.length - 1];
    if (top.nested || !top.owner) return { kind: "none", prefix };
    const frame = top.frames[top.frames.length - 1];
    if (last && last.t === "punct" && last.v === ":" && frame.key) {
      const def = inputDefs(frame, types).find((d) => d.name === frame.key);
      return { kind: "values", typeName: def ? namedType(def.type) : null, prefix };
    }
    if (frame.args) return { kind: "args", typeName: top.parentType, fieldName: top.owner, prefix };
    if (frame.typeName) return { kind: "inputFields", typeName: frame.typeName, prefix };
    return { kind: "none", prefix };
  }
  if (stack.length > 0) {
    return { kind: "fields", typeName: stack[stack.length - 1].typeName, prefix };
  }
  return { kind: "none", prefix };
}

function suggestionsFor(context: Context, types: TypeMap): Suggestion[] {
  const startsWith = (name: string) => name.toLowerCase().startsWith(context.prefix.toLowerCase());
  if (context.kind === "fields" && context.typeName) {
    return selectableFields(types, context.typeName)
      .filter((f) => startsWith(f.name))
      .map((f) => ({ label: f.name, detail: typeString(f.type), description: f.description }));
  }
  if (context.kind === "args" && context.typeName) {
    const type = types.get(context.typeName);
    const field = type && type.fields ? type.fields.find((f) => f.name === context.fieldName) : null;
    return ((field && field.args) || [])
      .filter((a) => startsWith(a.name))
      .map((a) => ({ label: a.name, detail: typeString(a.type) }));
  }
  if (context.kind === "inputFields" && context.typeName) {
    const type = types.get(context.typeName);
    return ((type && type.inputFields) || [])
      .filter((f) => startsWith(f.name))
      .map((f) => ({ label: f.name, detail: typeString(f.type), description: f.description }));
  }
  if (context.kind === "values" && context.typeName) {
    const type = types.get(context.typeName);
    if (!type || type.kind !== "ENUM") return [];
    return (type.enumValues || [])
      .filter((v) => startsWith(v.name))
      .map((v) => ({ label: v.name, detail: "enum " + type.name }));
  }
  if (context.kind === "types") {
    const parent = context.parentType ? types.get(context.parentType) : null;
    const possible = new Set(((parent && parent.possibleTypes) || []).map((t) => t.name));
    return [...types.values()]
      .filter((t) => ["OBJECT", "INTERFACE", "UNION"].includes(t.kind))
      .filter((t) => !t.name.startsWith("__") && startsWith(t.name))
      .sort((a, b) => Number(possible.has(b.name)) - Number(possible.has(a.name)) || a.name.localeCompare(b.name))
      .map((t) => ({
        label: t.name,
        detail: possible.has(t.name) ? "possible type" : t.kind.toLowerCase(),
        description: t.description,
      }));
  }
  if (context.kind === "variables") {
    return (context.names || [])
      .filter((n) => startsWith(n))
      .map((n) => ({ label: n, detail: "variable" }));
  }
  return [];
}

/* Breaks the query into one selection per line, indented by brace depth.
   Strings and comments are copied unchanged. */
function formatQuery(text: string): string {
  const lines: string[] = [];
  let depth = 0;
  let buf = "";
  let inString = false;
  const pad = () => "  ".repeat(depth);
  const flush = () => {
    const line = buf.trim();
    if (line) lines.push(pad() + line);
    buf = "";
  };
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (inString) {
      buf += c;
      if (c === '"' && text[i - 1] !== "\\") inString = false;
    } else if (c === '"') {
      inString = true;
      buf += c;
    } else if (c === "#") {
      let end = text.indexOf("\n", i);
      if (end < 0) end = text.length;
      flush();
      lines.push(pad() + text.slice(i, end).trim());
      i = end;
    } else if (c === "{") {
      buf += " {";
      flush();
      depth++;
    } else if (c === "}") {
      flush();
      depth = Math.max(0, depth - 1);
      lines.push(pad() + "}");
    } else if (c === "\n") {
      flush();
    } else if (/\s/.test(c)) {
      if (buf && !buf.endsWith(" ")) buf += " ";
    } else {
      buf += c;
    }
  }
  flush();
  return lines.join("\n");
}

function escapeHtml(text: string): string {
  return text.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
}

/**
 * The text after Enter at the selection `start`..`end`: the new line keeps the indentation of the
 * current line, plus one level after an opening brace. Returns the new text and the caret index.
 */
function newlineWithIndent(text: string, start: number, end: number): { text: string; caret: number } {
  const lineStart = text.lastIndexOf("\n", start - 1) + 1;
  const line = text.slice(lineStart, start);
  const indent = /^[ \t]*/.exec(line)![0];
  const extra = /\{\s*$/.test(line) ? "  " : "";
  const insert = "\n" + indent + extra;
  return { text: text.slice(0, start) + insert + text.slice(end), caret: start + insert.length };
}

/**
 * Types `}` at the selection. When only whitespace precedes it on its line, the line takes the
 * indentation of the line holding the matching `{`.
 */
function insertClosingBrace(text: string, start: number, end: number): { text: string; caret: number } {
  const lineStart = text.lastIndexOf("\n", start - 1) + 1;
  const before = text.slice(lineStart, start);
  let depth = 0;
  let open = -1;
  for (let i = start - 1; i >= 0; i--) {
    if (text[i] === "}") depth++;
    else if (text[i] === "{" && depth-- === 0) {
      open = i;
      break;
    }
  }
  if (open === -1 || !/^[ \t]*$/.test(before)) {
    return { text: text.slice(0, start) + "}" + text.slice(end), caret: start + 1 };
  }
  const openLineStart = text.lastIndexOf("\n", open - 1) + 1;
  const indent = /^[ \t]*/.exec(text.slice(openLineStart))![0];
  return {
    text: text.slice(0, lineStart) + indent + "}" + text.slice(end),
    caret: lineStart + indent.length + 1,
  };
}

/** One token of a document as the highlighter sees it: `cls` is null for whitespace. */
interface HighlightToken {
  cls: string | null;
  value: string;
  start: number;
}

function wrapToken(cls: string | null, text: string, flagged = false): string {
  const classes = [cls ? "tok-" + cls : "", flagged ? "problem" : ""].filter(Boolean).join(" ");
  return classes ? '<span class="' + classes + '">' + escapeHtml(text) + "</span>" : escapeHtml(text);
}

/* Returns HTML for a GraphQL document. The text content is identical to the input,
   so the output can sit behind a transparent textarea. Text inside a `problems` range
   (see validateQuery) gets the `problem` class. */
function highlightGraphQL(text: string, problems: Problem[] = []): string {
  const pattern = /(#[^\n]*)|("(?:\\.|[^"\\\n])*"?)|(\$[A-Za-z_]\w*)|(@[A-Za-z_]\w*)|(-?\d[\d.eE+-]*)|([A-Za-z_]\w*)|(\.\.\.)|([{}()[\]:=!|&,])|(\s+)|([\s\S])/g;
  const tokens: HighlightToken[] = [];
  let m: RegExpExecArray | null;
  while ((m = pattern.exec(text)) !== null) {
    const value = m[0];
    let cls: string | null = null;
    if (m[1]) cls = "comment";
    else if (m[2]) cls = "string";
    else if (m[3]) cls = "variable";
    else if (m[4]) cls = "directive";
    else if (m[5]) cls = "number";
    else if (m[6]) cls = "name";
    else if (m[7] || m[8]) cls = "punct";
    tokens.push({ cls, value, start: m.index });
  }

  const significant = (index: number, step: number): HighlightToken | null => {
    for (let j = index + step; j >= 0 && j < tokens.length; j += step) {
      if (tokens[j].cls !== null) return tokens[j];
    }
    return null;
  };

  let parenDepth = 0;
  const out: string[] = [];
  for (let i = 0; i < tokens.length; i++) {
    const tok = tokens[i];
    if (tok.cls === "punct" && tok.value === "(") parenDepth++;
    if (tok.cls === "punct" && tok.value === ")") parenDepth = Math.max(0, parenDepth - 1);
    const end = tok.start + tok.value.length;
    const flagged = problems.some((p) => tok.start < p.end && end > p.start);

    if (tok.cls === "name") {
      const prev = significant(i, -1);
      const next = significant(i, 1);
      let name = "field";
      if (KEYWORDS.has(tok.value)) name = "keyword";
      else if (next && next.value === ":") name = parenDepth > 0 ? "arg" : "alias";
      else if (prev && prev.value === "on") name = "type";
      else if (prev && prev.value === "fragment") name = "type";
      else if (prev && prev.value === "...") name = "fragment";
      out.push(wrapToken(name, tok.value, flagged));
    } else {
      out.push(wrapToken(tok.cls, tok.value, flagged));
    }
  }
  return out.join("");
}

/* Returns HTML for a JSON document (used for responses). */
function highlightJson(text: string): string {
  const pattern = /("(?:\\.|[^"\\])*")(\s*:)?|(-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?)|(true|false|null)|([{}[\],:])|(\s+)|([\s\S])/g;
  let out = "";
  let m: RegExpExecArray | null;
  while ((m = pattern.exec(text)) !== null) {
    if (m[1] !== undefined) {
      out += m[2] ? wrapToken("key", m[1]) + wrapToken("punct", m[2]) : wrapToken("string", m[1]);
    } else if (m[3] !== undefined) out += wrapToken("number", m[3]);
    else if (m[4] !== undefined) out += wrapToken("keyword", m[4]);
    else if (m[5] !== undefined) out += wrapToken("punct", m[5]);
    else out += escapeHtml(m[0]);
  }
  return out;
}

/** An operation in a document: `type` is its keyword, `name` is null when anonymous. */
export interface Operation {
  type: OperationKind;
  name: string | null;
  start: number;
  end: number | null;
}

export interface Fragment {
  name: string | null;
  start: number;
  end: number | null;
}

/**
 * The definitions in a document: operations as `{ type, name, start, end }` and fragments as
 * `{ name, start, end }`. `name` is null when anonymous. A top-level `{ ... }` with no keyword is
 * an anonymous query. Offsets are character indexes; `end` is null if the body never closes.
 */
function definitionsOf(text: string): { operations: Operation[]; fragments: Fragment[] } {
  const tokens = tokenize(text);
  const operations: Operation[] = [];
  const fragments: Fragment[] = [];
  let braces = 0;
  let parens = 0;
  let bodyPending = false;
  let open: { end: number | null } | null = null;
  for (let i = 0; i < tokens.length; i++) {
    const tok = tokens[i];
    if (tok.t === "punct") {
      if (tok.v === "(") parens++;
      else if (tok.v === ")") parens--;
      else if (tok.v === "{") {
        if (braces === 0 && parens === 0) {
          if (!bodyPending) {
            const anonymous: Operation = { type: "query", name: null, start: tok.at, end: null };
            operations.push(anonymous);
            open = anonymous;
          }
          bodyPending = false;
        }
        braces++;
      } else if (tok.v === "}") {
        braces--;
        if (braces === 0 && parens === 0 && open) {
          open.end = tok.at + 1;
          open = null;
        }
      }
    } else if (tok.t === "name" && braces === 0 && parens === 0) {
      const next = tokens[i + 1];
      const name = next && next.t === "name" ? next.v : null;
      if (isOperationKind(tok.v)) {
        const operation: Operation = { type: tok.v, name, start: tok.at, end: null };
        operations.push(operation);
        open = operation;
        bodyPending = true;
      } else if (tok.v === "fragment") {
        const fragment: Fragment = { name, start: tok.at, end: null };
        fragments.push(fragment);
        open = fragment;
        bodyPending = true;
      }
    }
  }
  return { operations, fragments };
}

/** The operations in a document, in order, as `{ type, name }`. */
function operationsOf(text: string) {
  return definitionsOf(text).operations.map(({ type, name }) => ({ type, name }));
}

/**
 * The text to send for one operation: its own source plus the fragments it uses, directly or
 * through other fragments. Other operations are left out, so a document with several anonymous
 * operations can still run the chosen one.
 */
function operationSource(text: string, operation: Pick<Operation, "start" | "end">): string {
  const { fragments } = definitionsOf(text);
  const body = text.slice(operation.start, operation.end ?? text.length);
  const pieces: string[] = [body];
  const included = new Set<string>();
  const pending: string[] = [body];
  while (pending.length > 0) {
    const source = pending.pop() ?? "";
    for (const match of source.matchAll(/\.\.\.\s*([A-Za-z_][A-Za-z0-9_]*)/g)) {
      const name = match[1];
      const fragment = fragments.find((f) => f.name === name);
      if (!fragment || included.has(name)) continue;
      included.add(name);
      const fragmentText = text.slice(fragment.start, fragment.end ?? text.length);
      pieces.push(fragmentText);
      pending.push(fragmentText);
    }
  }
  return pieces.join("\n\n");
}

const COMPOSITE_KINDS: readonly TypeKind[] = ["OBJECT", "INTERFACE", "UNION"];
const BUILT_IN_SCALARS = ["Int", "Float", "String", "Boolean", "ID"];

/**
 * Problems in a document, checked against the schema: `{ start, end, message }` per problem, where
 * `start`..`end` covers the name the problem is about. Parsing stops at the first syntax error, which
 * is usually a query still being typed, so only problems before that point are reported.
 * `types` and `roots` are as for completionContext.
 */
function validateQuery(text: string, types: TypeMap, roots: Roots): Problem[] {
  const tokens = tokenize(text);
  const fragmentNames = new Set(definitionsOf(text).fragments.map((f) => f.name));
  const problems: Problem[] = [];
  const STOP = {};
  let p = 0;

  const atPunct = (v: string) => tokens[p]?.t === "punct" && tokens[p].v === v;
  const atName = (v?: string) => tokens[p]?.t === "name" && (v === undefined || tokens[p].v === v);
  const expectPunct = (v: string) => {
    if (!atPunct(v)) throw STOP;
    p++;
  };
  const nameTok = (): NameToken => {
    const tok = tokens[p];
    if (tok?.t !== "name") throw STOP;
    p++;
    return tok;
  };
  const problem = (tok: NameToken, message: string) => {
    problems.push({ start: tok.at, end: tok.at + tok.v.length, message });
  };

  const fieldOf = (typeName: string | null, name: NameToken): Field | null => {
    if (!typeName || name.v.startsWith("__")) return null;
    const type = types.get(typeName);
    const field = type && type.fields ? type.fields.find((f) => f.name === name.v) : undefined;
    if (!field) problem(name, `Cannot query field "${name.v}" on type "${typeName}".`);
    return field || null;
  };

  const checkType = (tok: NameToken): string | null => {
    if (types.has(tok.v)) return tok.v;
    problem(tok, `Unknown type "${tok.v}".`);
    return null;
  };

  const skipValue = () => {
    if (atPunct("$")) {
      p++;
      nameTok();
    } else if (atPunct("[")) {
      p++;
      while (!atPunct("]")) skipValue();
      p++;
    } else if (atPunct("{")) {
      p++;
      while (!atPunct("}")) {
        nameTok();
        expectPunct(":");
        skipValue();
      }
      p++;
    } else if (tokens[p] && ["name", "str", "num"].includes(tokens[p].t)) {
      p++;
    } else {
      throw STOP;
    }
  };

  // `field` is null when the arguments belong to a directive or an unknown field: nothing to check.
  const parseArguments = (field: Field | null, owner: string): Set<string> => {
    const given = new Set<string>();
    expectPunct("(");
    while (!atPunct(")")) {
      const name = nameTok();
      expectPunct(":");
      if (field && !(field.args || []).some((a) => a.name === name.v)) {
        problem(name, `Unknown argument "${name.v}" on field "${owner}".`);
      }
      given.add(name.v);
      skipValue();
    }
    p++;
    return given;
  };

  const parseDirectives = () => {
    while (atPunct("@")) {
      p++;
      nameTok();
      if (atPunct("(")) parseArguments(null, "");
    }
  };

  // Checks each variable's type; default values and directives are skipped.
  const parseVariables = () => {
    expectPunct("(");
    let depth = 1;
    while (depth > 0) {
      if (!tokens[p]) throw STOP;
      if (atPunct("$") && tokens[p + 1]?.t === "name" && tokens[p + 2]?.t === "punct" && tokens[p + 2].v === ":") {
        p += 3;
        while (atPunct("[")) p++;
        const type = nameTok();
        if (!BUILT_IN_SCALARS.includes(type.v)) checkType(type);
        continue;
      }
      if (atPunct("(")) depth++;
      else if (atPunct(")")) depth--;
      p++;
    }
  };

  const parseSelectionSet = (typeName: string | null): void => {
    expectPunct("{");
    while (!atPunct("}")) parseSelection(typeName);
    p++;
  };

  const parseSelection = (parentType: string | null): void => {
    if (!tokens[p]) throw STOP;
    if (atPunct("...")) {
      p++;
      if (atName() && !atName("on")) {
        const name = nameTok();
        if (!fragmentNames.has(name.v)) problem(name, `Unknown fragment "${name.v}".`);
        parseDirectives();
        return;
      }
      let condition = parentType;
      if (atName("on")) {
        p++;
        condition = checkType(nameTok());
      }
      parseDirectives();
      parseSelectionSet(condition);
      return;
    }

    let name = nameTok();
    if (atPunct(":")) {
      p++;
      name = nameTok();
    }
    const field = parentType ? fieldOf(parentType, name) : null;
    const args = atPunct("(") ? parseArguments(field, `${parentType}.${name.v}`) : new Set<string>();
    parseDirectives();
    if (field) {
      for (const arg of field.args || []) {
        if (arg.type.kind === "NON_NULL" && arg.defaultValue == null && !args.has(arg.name)) {
          problem(name, `Field "${name.v}" argument "${arg.name}" of type "${typeString(arg.type)}" is required, but it is not provided.`);
        }
      }
    }

    const target = field ? types.get(namedType(field.type) ?? "") : undefined;
    const childType = target && COMPOSITE_KINDS.includes(target.kind) ? target.name : null;
    if (atPunct("{")) {
      if (field && !childType) {
        problem(name, `Field "${name.v}" must not have a selection since type "${typeString(field.type)}" has no subfields.`);
      }
      parseSelectionSet(childType);
    } else if (field && childType) {
      problem(name, `Field "${name.v}" of type "${typeString(field.type)}" must have a selection of subfields.`);
    }
  };

  const parseDefinition = () => {
    if (atName("fragment")) {
      p++;
      nameTok();
      if (!atName("on")) throw STOP;
      p++;
      const condition = checkType(nameTok());
      parseDirectives();
      parseSelectionSet(condition);
    } else if (OPERATION_KEYWORDS.some((k) => atName(k))) {
      const keyword = nameTok();
      if (atName()) p++; // operation name
      if (atPunct("(")) parseVariables();
      parseDirectives();
      const root = roots[keyword.v as OperationKind];
      if (!root) problem(keyword, `The schema does not define a ${keyword.v} type.`);
      parseSelectionSet(root || null);
    } else if (atPunct("{")) {
      parseSelectionSet(roots.query || null);
    } else {
      throw STOP;
    }
  };

  try {
    while (p < tokens.length) parseDefinition();
  } catch (error) {
    if (error !== STOP) throw error;
  }
  return problems;
}

export {
  tokenize,
  definitionsOf,
  operationsOf,
  operationSource,
  validateQuery,
  namedType,
  typeString,
  fieldAt,
  variableAt,
  completionContext,
  suggestionsFor,
  formatQuery,
  escapeHtml,
  newlineWithIndent,
  insertClosingBrace,
  highlightGraphQL,
  highlightJson,
};
