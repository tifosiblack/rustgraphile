"use strict";

import {
  namedType,
  definitionsOf,
  operationSource,
  completionContext,
  suggestionsFor,
  formatQuery,
  escapeHtml,
  highlightGraphQL,
  highlightJson,
  fieldAt,
  variableAt,
  selectableFields,
  validateQuery,
  newlineWithIndent,
  insertClosingBrace,
  typeString,
  type Context,
  type Operation,
  type Problem,
  type Suggestion,
} from "./engine.ts";
import { argumentKey, buildDocument, enumArgument, hasChildren, listItems, listLiteral, objectFields, objectLiteral, scanFields, toggleSelection } from "./tree.ts";
import {
  applySessionToken,
  liveToken,
  loginUrl,
  pkceChallenge,
  randomString,
  tokenRequestBody,
} from "./auth.ts";
import type { Field, InputValue, IntrospectionResult, OperationKind, Roots, SchemaType, TypeMap } from "./schema.ts";
import { uploadTargets, withFilePlaceholders } from "./uploads.ts";

/* UI: schema loading, explorer, editor overlay, completion popup, docs,
   history and request handling. Pure logic lives in engine.ts. */

const ENDPOINT = "/graphql";
const SCHEMA_EVENTS = "/schema/events";
const HISTORY_KEY = "rustgraphile.history";

/** A successful request, as the History panel stores it. */
interface HistoryEntry {
  query: string;
  variables: string;
  at: string;
}

const INTROSPECTION_QUERY = `query {
  __schema {
    queryType { name }
    mutationType { name }
    subscriptionType { name }
    types {
      kind name description
      fields(includeDeprecated: true) {
        name description
        args(includeDeprecated: true) { name type { ...TypeRef } defaultValue }
        type { ...TypeRef }
      }
      enumValues(includeDeprecated: false) { name }
      inputFields { name description type { ...TypeRef } defaultValue }
      possibleTypes { name }
    }
  }
}
fragment TypeRef on __Type {
  kind name
  ofType { kind name ofType { kind name ofType { kind name } } }
}`;

function $(id: "query"): HTMLTextAreaElement;
function $(id: "variables" | "headers"): HTMLTextAreaElement;
function $(id: "filter" | "docs-filter"): HTMLInputElement;
function $(id: string): HTMLElement;
function $(id: string): HTMLElement {
  return document.getElementById(id) as HTMLElement;
}
const queryBox = $("query");
const highlightBox = $("highlight");
const suggestBox = $("suggest");
const hoverBox = $("hover");
const mirror = $("mirror");
const OPERATION_SECTIONS: [OperationKind, string][] = [
  ["query", "Queries"],
  ["mutation", "Mutations"],
  ["subscription", "Subscriptions"],
];

let types: TypeMap = new Map();
let selected = new Set<string>();
/** Argument values typed in the Explorer, by argumentKey. Written into the operation with their field. */
const argValues = new Map<string, string>();
const expanded = new Set<string>();
let activeKey: string | null = null;
let roots: Roots = { query: "Query", mutation: null, subscription: null };
let suggestions: Suggestion[] = [];
let active = 0;
let suggestionTarget: { start: number; end: number } | null = null;
let problems: Problem[] = [];

function setStatus(message: string | undefined) {
  $("status").textContent = message || "";
}

/**
 * Whether the server takes files. Introspection lists only the types a field reaches, so the `Upload` scalar of
 * the `uploads` plugin is missing from it. A mutation declaring an unused `Upload` variable fails only on the
 * unused variable when the scalar exists, and also on the unknown type when it does not.
 */
async function acceptsUploads(): Promise<boolean> {
  try {
    const response = await fetch(ENDPOINT, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ query: "mutation ($file: Upload) { __typename }" }),
    });
    const body: { errors?: { message: string }[] } = await response.json();
    const errors = body.errors || [];
    return errors.length > 0 && errors.every((e) => e.message === 'Variable "$file" is not used');
  } catch (_) {
    return false;
  }
}

async function loadSchema() {
  try {
    const uploads = acceptsUploads();
    const response = await fetch(ENDPOINT, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ query: INTROSPECTION_QUERY }),
    });
    const body: IntrospectionResult = await response.json();
    if (body.errors || !body.data) {
      setStatus("Completion unavailable: " + (body.errors ? body.errors[0].message : response.status));
      return;
    }
    const schema = body.data.__schema;
    roots = {
      query: schema.queryType ? schema.queryType.name : null,
      mutation: schema.mutationType ? schema.mutationType.name : null,
      subscription: schema.subscriptionType ? schema.subscriptionType.name : null,
    };
    types = new Map(schema.types.map((t): [string, SchemaType] => [t.name, t]));
    if (!types.has("Upload") && (await uploads)) {
      types.set("Upload", { kind: "SCALAR", name: "Upload", description: "A file sent with a multipart request." });
    }
    renderExplorer();
    syncFromEditor();
    refreshEditor();
    renderDocs();
  } catch (err) {
    setStatus("Could not load schema: " + (err as Error).message);
  }
}

/* ---- Live reload: the server announces each schema reload, and the schema is fetched again.
   EventSource reconnects by itself, so a server restart also refreshes the schema. ---- */

function followSchemaReloads() {
  const events = new EventSource(SCHEMA_EVENTS);
  let opened = false;
  events.addEventListener("open", () => {
    // The first open follows the initial load; later opens are reconnects that may have missed a reload.
    if (opened) loadSchema();
    opened = true;
  });
  events.addEventListener("schema", () => loadSchema());
}

/* ---- Explorer: one section per operation type, collapsible ---- */

const collapsedSections = new Set<OperationKind>();

function renderExplorer() {
  const filter = $("filter").value.trim().toLowerCase();
  const container = $("fields");
  const scrollTop = container.scrollTop;
  container.textContent = "";
  for (const [kind, label] of OPERATION_SECTIONS) {
    const rootName = roots[kind];
    const root = rootName ? types.get(rootName) : undefined;
    const fields = ((root && root.fields) || [])
      .filter((f) => !filter || f.name.toLowerCase().includes(filter))
      .sort((a, b) => a.name.localeCompare(b.name));
    const open = !collapsedSections.has(kind);
    container.appendChild(sectionHeading(kind, label, open, rootName ? fields.length : null));
    if (!open) continue;

    if (!rootName) {
      container.appendChild(note("No " + label.toLowerCase() + " in this schema"));
      continue;
    }
    if (fields.length === 0) {
      container.appendChild(note(filter ? "No matches" : "None"));
    }
    for (const field of fields) {
      container.appendChild(treeNode(kind, field, field.name, 0));
    }
  }
  container.scrollTop = scrollTop;
}

/** A section's title row. Clicking it opens or closes the section; `count` is null when the schema has no such root. */
function sectionHeading(kind: OperationKind, label: string, open: boolean, count: number | null): HTMLButtonElement {
  const heading = document.createElement("button");
  heading.type = "button";
  heading.className = "section-title " + kind;
  heading.setAttribute("aria-expanded", String(open));
  const chevron = document.createElement("span");
  chevron.className = "chev";
  chevron.textContent = open ? "▾" : "▸";
  heading.append(chevron, count === null ? label : label + " (" + count + ")");
  heading.addEventListener("click", () => {
    if (collapsedSections.has(kind)) collapsedSections.delete(kind);
    else collapsedSections.add(kind);
    renderExplorer();
  });
  return heading;
}

function note(text: string): HTMLDivElement {
  const element = document.createElement("div");
  element.className = "section-note";
  element.textContent = text;
  return element;
}

function treeNode(kind: OperationKind, field: Field, key: string, depth: number): HTMLDivElement {
  const wrapper = document.createElement("div");
  const row = document.createElement("div");
  const returns = namedType(field.type) || "";
  const args = (field.args || []).map((a) => a.name + ": " + (namedType(a.type) || "")).join(", ");
  // The signature is kept in the tooltip, so the list itself stays compact.
  const signature = field.name + (args ? "(" + args + ")" : "") + ": " + returns;
  row.className = "field node " + kind + (key === activeKey ? " active" : "");
  row.dataset.key = key;
  row.style.paddingLeft = depth * 14 + 4 + "px";
  row.title = (field.description ? field.description + "\n" : "") + signature;

  const expandable = hasChildren(types, field) || (field.args || []).length > 0;
  const chevron = document.createElement("span");
  chevron.className = "chev";
  chevron.textContent = expandable ? (expanded.has(key) ? "▾" : "▸") : "";
  if (expandable) {
    chevron.addEventListener("click", (event) => {
      event.stopPropagation();
      if (expanded.has(key)) expanded.delete(key);
      else expanded.add(key);
      renderExplorer();
    });
  }

  const box = document.createElement("input");
  box.type = "checkbox";
  box.checked = selected.has(key);
  box.setAttribute("aria-label", "Select " + key);
  box.addEventListener("change", () => setSelected(key, box.checked));

  const name = document.createElement("span");
  name.className = "name";
  name.textContent = field.name;
  const type = document.createElement("span");
  type.className = "type";
  type.textContent = ": " + typeString(field.type);

  row.append(chevron, box, name, type);
  row.addEventListener("click", (event) => {
    if (event.target === box || event.target === chevron) return;
    box.click();
  });
  wrapper.appendChild(row);

  if (expandable && expanded.has(key)) {
    if (field.args && field.args.length) wrapper.appendChild(argumentsBranch(key, field.args, depth + 1));
    const children = selectableFields(types, returns).sort((a, b) => a.name.localeCompare(b.name));
    for (const child of children) {
      wrapper.appendChild(treeNode(kind, child, key + "/" + child.name, depth + 1));
    }
  }
  return wrapper;
}

/** Open state of a field's arguments branch, by field key. Unset, it is open when one of the arguments holds a value. */
const argumentsOpen = new Map<string, boolean>();

/** The arguments of an expanded field, under one branch that opens and closes, so the tree shows fewer rows. */
function argumentsBranch(key: string, args: InputValue[], depth: number): HTMLDivElement {
  const wrapper = document.createElement("div");
  const hasValue = args.some((arg) => argValues.has(argumentKey(key, arg.name)));
  const open = argumentsOpen.get(key) ?? hasValue;
  const row = document.createElement("div");
  row.className = "field node arguments-branch";
  row.style.paddingLeft = depth * 14 + 4 + "px";
  const chevron = document.createElement("span");
  chevron.className = "chev";
  chevron.textContent = open ? "▾" : "▸";
  const label = document.createElement("span");
  label.className = "label";
  label.textContent = "Arguments (" + args.length + ")";
  row.append(chevron, label);
  row.addEventListener("click", () => {
    argumentsOpen.set(key, !open);
    renderExplorer();
  });
  wrapper.append(row);
  if (open) wrapper.append(argumentRows(key, args, depth + 1));
  return wrapper;
}

/**
 * The arguments of an expanded field, one value editor each, shown apart from the selectable fields.
 * A value entered here is written into the operation as `name: value`, and checks its field.
 */
function argumentRows(key: string, args: InputValue[], depth: number): HTMLDivElement {
  const block = document.createElement("div");
  block.className = "arguments";
  block.style.paddingLeft = depth * 14 + 4 + "px";
  for (const arg of args) {
    block.append(argumentRow(arg, argValues.get(argumentKey(key, arg.name)) ?? "", (value) => setArgument(key, arg.name, value), argumentKey(key, arg.name), false));
  }
  return block;
}

/** One argument or input field: its name, its type, and the editor for its value. `path` keys its open state; `collapsible` marks a nested input. */
function argumentRow(arg: InputValue, text: string, onChange: (text: string) => void, path: string, collapsible: boolean): HTMLDivElement {
  const row = document.createElement("div");
  row.className = "argument";
  row.title = arg.description || "";
  const name = document.createElement("span");
  name.className = "arg-name";
  name.textContent = arg.name;
  const type = document.createElement("span");
  type.className = "type";
  type.textContent = typeString(arg.type);
  row.append(name, type, valueEditor(arg, text, onChange, path, collapsible));
  return row;
}

/** The editor for a value of the argument's type: a select for an enum, the fields of an input object, a text box otherwise. */
function valueEditor(arg: InputValue, text: string, onChange: (text: string) => void, path: string, collapsible: boolean): HTMLElement {
  const enumType = enumArgument(types, arg);
  if (enumType) return enumControl(text, arg.name, enumType, onChange);
  const named = namedType(arg.type);
  if (named && types.get(named)?.kind === "INPUT_OBJECT") return inputEditor(arg, text, onChange, path, collapsible);
  return valueInput(arg, text, onChange);
}

/** Open state of nested input objects and lists, by path. Unset, a nested one is open when it holds a value. */
const inputOpen = new Map<string, boolean>();

/**
 * An input object, or a list of them, expanded into one row per field or per item. The box on top takes the whole
 * value, a literal or a `$name`; the rows show only when the text is a literal of that shape. A nested input is
 * collapsed unless it holds a value, so a recursive input type (a filter with `and: [Filter!]`) is not expanded
 * until the user opens it.
 */
function inputEditor(arg: InputValue, text: string, onChange: (text: string) => void, path: string, collapsible: boolean): HTMLDivElement {
  const block = document.createElement("div");
  block.className = "input-value";
  block.append(valueInput(arg, text, onChange));
  // A lone `$name` is a variable, not a value to expand: its rows start empty, and editing one replaces the variable.
  const trimmed = /^\$[_A-Za-z][_0-9A-Za-z]*$/.test(text.trim()) ? "" : text.trim();
  const listRef = arg.type.kind === "NON_NULL" && arg.type.ofType ? arg.type.ofType : arg.type;
  const isList = listRef.kind === "LIST";
  const itemType = isList ? listRef.ofType : null;
  const literal = trimmed === "" || trimmed.startsWith("[") || trimmed.startsWith("{");
  const items = isList && literal ? listItems(trimmed) : [];
  const fields = isList ? null : objectFields(trimmed);
  if (isList ? !itemType || !literal : !fields) return block;
  const hasValue = isList ? items.length > 0 : (fields?.size ?? 0) > 0;

  const open = !collapsible || (inputOpen.get(path) ?? hasValue);
  if (collapsible) {
    block.append(
      actionButton(`${open ? "▾" : "▸"} ${isList ? "Items" : "Fields"}`, () => {
        inputOpen.set(path, !open);
        renderExplorer();
      }),
    );
  }
  if (!open) return block;

  const rows = document.createElement("div");
  rows.className = "arguments";
  block.append(rows);
  if (isList && itemType) {
    items.forEach((item, i) => {
      const entry = document.createElement("div");
      entry.className = "list-item";
      entry.append(
        valueEditor({ ...arg, type: itemType }, item, (value) => {
          const next = [...items];
          next[i] = value;
          onChange(listLiteral(next));
        }, `${path}[${i}]`, false),
        actionButton("Remove item", () => onChange(listLiteral(items.filter((_, j) => j !== i)))),
      );
      rows.append(entry);
    });
    rows.append(actionButton("+ Add item", () => onChange(listLiteral([...items, "{}"]))));
  } else if (fields) {
    const inputFields = types.get(namedType(arg.type) ?? "")?.inputFields || [];
    for (const field of inputFields) {
      rows.append(
        argumentRow(field, fields.get(field.name) ?? "", (value) => {
          const next = new Map(fields);
          if (value) next.set(field.name, value);
          else next.delete(field.name);
          onChange(objectLiteral(next));
        }, `${path}/${field.name}`, true),
      );
    }
  }
  return block;
}

function actionButton(label: string, onClick: () => void): HTMLButtonElement {
  const button = document.createElement("button");
  button.type = "button";
  button.className = "arg-action";
  button.textContent = label;
  button.addEventListener("click", onClick);
  return button;
}

/** The text box for a value: a literal, or a `$variable`. */
function valueInput(arg: InputValue, text: string, onChange: (text: string) => void): HTMLInputElement {
  const value = document.createElement("input");
  value.className = "arg-value";
  value.placeholder = arg.defaultValue ? "= " + arg.defaultValue : "value or $name";
  value.value = text;
  value.setAttribute("aria-label", "Value of " + arg.name);
  value.addEventListener("change", () => onChange(value.value.trim()));
  return value;
}

/**
 * A select for an enum argument, or a multiple select for a list of enums. A current value that is
 * not one of the enum's values (such as a `$variable`) is listed too, so it stays visible.
 */
function enumControl(
  text: string,
  name: string,
  info: { values: string[]; multiple: boolean },
  onChange: (text: string) => void,
): HTMLSelectElement {
  const select = document.createElement("select");
  select.className = "arg-value";
  select.multiple = info.multiple;
  select.setAttribute("aria-label", "Value of " + name);
  const chosen = info.multiple ? listItems(text) : listItems(text).slice(0, 1);
  if (!info.multiple) select.add(new Option("(none)", ""));
  const options = [...info.values, ...chosen.filter((item) => !info.values.includes(item))];
  for (const item of options) {
    const option = new Option(item, item);
    option.selected = chosen.includes(item);
    select.add(option);
  }
  if (info.multiple) select.size = Math.min(4, options.length);
  select.addEventListener("change", () => {
    const picked = [...select.selectedOptions].map((option) => option.value).filter(Boolean);
    onChange(info.multiple ? (picked.length ? "[" + picked.join(", ") + "]" : "") : (picked[0] ?? ""));
  });
  return select;
}

/** Stores one argument value, selects its field so the argument is written, then rewrites the editor. */
function setArgument(key: string, name: string, value: string) {
  const argKey = argumentKey(key, name);
  if (value) {
    argValues.set(argKey, value);
    selected = toggleSelection(selected, key, true);
  } else {
    argValues.delete(argKey);
  }
  writeSelection();
  renderExplorer();
}

/** Checks or unchecks a tree node, then rewrites the editor from the whole selection. */
function setSelected(key: string, checked: boolean) {
  selected = toggleSelection(selected, key, checked);
  writeSelection();
  renderExplorer();
}

/** The checkboxes and argument values mirror the editor, so typed edits show up in the tree too. */
function syncFromEditor() {
  const scanned = scanFields(queryBox.value);
  const next = new Set(scanned.keys);
  const sameKeys = next.size === selected.size && [...next].every((k) => selected.has(k));
  const sameValues =
    scanned.values.size === argValues.size && [...scanned.values].every(([k, v]) => argValues.get(k) === v);
  if (sameKeys && sameValues) return;
  selected = next;
  argValues.clear();
  for (const [k, v] of scanned.values) argValues.set(k, v);
  renderExplorer();
}

/** Expands the tree down to the field at the caret and scrolls its row into view. */
function followCaret() {
  const key = scanFields(queryBox.value, queryBox.selectionStart).caretKey;
  if (!key || key === activeKey) return;
  activeKey = key;
  const parts = key.split("/");
  for (let i = 1; i < parts.length; i++) expanded.add(parts.slice(0, i).join("/"));
  renderExplorer();
  const row = $("fields").querySelector('[data-key="' + CSS.escape(key) + '"]');
  if (row) row.scrollIntoView({ block: "nearest" });
}

function writeSelection() {
  const { text, variables } = buildDocument(types, roots, selected, argValues);
  queryBox.value = text;
  addVariables(variables);
  queryBox.dispatchEvent(new Event("input"));
}

/** Adds any variable the selection needs to the Variables panel, leaving existing values alone. */
function addVariables(variables: { name: string; type: string }[]) {
  if (variables.length === 0) return;
  let values: Record<string, unknown>;
  try {
    values = JSON.parse($("variables").value || "{}");
  } catch {
    return;
  }
  if (!values || typeof values !== "object" || Array.isArray(values)) return;
  for (const v of variables) {
    if (!(v.name in values)) values[v.name] = null;
  }
  $("variables").value = JSON.stringify(values, null, 2);
  saveLast();
}

/* ---- Editor: highlight overlay and completion ---- */

function refreshEditor() {
  problems = types.size > 0 ? validateQuery(queryBox.value, types, roots) : [];
  highlightBox.innerHTML = highlightGraphQL(queryBox.value, problems) + "\n";
  highlightBox.scrollTop = queryBox.scrollTop;
  highlightBox.scrollLeft = queryBox.scrollLeft;
  renderUploadPickers();
  saveLast();
}

/* Where the character boundary at `index` sits, in editor content coordinates. */
function markerAt(index: number) {
  const style = getComputedStyle(queryBox);
  mirror.style.width = queryBox.clientWidth + "px";
  mirror.style.font = style.font;
  mirror.style.lineHeight = style.lineHeight;
  mirror.style.padding = style.padding;
  mirror.textContent = queryBox.value.slice(0, index);
  const marker = document.createElement("span");
  marker.textContent = "\u200b";
  mirror.appendChild(marker);
  return { top: marker.offsetTop, left: marker.offsetLeft };
}

/* Measures where the caret is, so the popup can sit next to it. */
function caretPosition(index: number) {
  const marker = markerAt(index);
  const lineHeight = parseFloat(getComputedStyle(queryBox).lineHeight) || 18;
  const editor = $("editor");
  return {
    top: marker.top - queryBox.scrollTop + lineHeight,
    left: Math.min(marker.left, Math.max(0, editor.clientWidth - 260)),
  };
}

/* The character under a point in editor content coordinates. */
function indexAtPoint(x: number, y: number): number {
  const length = queryBox.value.length;
  // Boundary tops never decrease. Find the last boundary at or above the pointer, which sits
  // on the pointer's line, then the first boundary on that line.
  let lo = 0;
  let hi = length;
  while (lo < hi) {
    const mid = (lo + hi + 1) >> 1;
    if (markerAt(mid).top <= y) lo = mid;
    else hi = mid - 1;
  }
  const lineTop = markerAt(lo).top;
  hi = lo;
  lo = 0;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (markerAt(mid).top < lineTop - 1) lo = mid + 1;
    else hi = mid;
  }
  let index = lo;
  while (index < length) {
    const next = markerAt(index + 1);
    if (Math.abs(next.top - lineTop) > 1 || next.left > x) break;
    index++;
  }
  return index;
}

/* ---- Sidebar width: drag or use the arrow keys on the splitter; remembered across reloads ---- */

const SIDEBAR_KEY = "rustgraphile.sidebar";
const MIN_SIDEBAR = 160;
const explorer = $("explorer");
const splitter = $("splitter");

function setSidebarWidth(width: number): number {
  const max = Math.max(MIN_SIDEBAR, window.innerWidth - 300);
  const clamped = Math.min(max, Math.max(MIN_SIDEBAR, Math.round(width)));
  explorer.style.width = clamped + "px";
  return clamped;
}

try {
  const saved = Number(localStorage.getItem(SIDEBAR_KEY));
  if (saved) setSidebarWidth(saved);
} catch {
  /* storage unavailable: keep the default width */
}

function rememberSidebarWidth() {
  try {
    localStorage.setItem(SIDEBAR_KEY, String(explorer.offsetWidth));
  } catch {
    /* storage unavailable: the width just is not remembered */
  }
}

splitter.addEventListener("pointerdown", (event) => {
  event.preventDefault();
  splitter.setPointerCapture(event.pointerId);
  splitter.classList.add("dragging");
  document.body.classList.add("resizing");
});

splitter.addEventListener("pointermove", (event) => {
  if (!splitter.hasPointerCapture(event.pointerId)) return;
  setSidebarWidth(event.clientX - explorer.getBoundingClientRect().left);
});

function endDrag(event: PointerEvent) {
  if (!splitter.hasPointerCapture(event.pointerId)) return;
  splitter.releasePointerCapture(event.pointerId);
  splitter.classList.remove("dragging");
  document.body.classList.remove("resizing");
  rememberSidebarWidth();
}
splitter.addEventListener("pointerup", endDrag);
splitter.addEventListener("pointercancel", endDrag);

splitter.addEventListener("keydown", (event) => {
  const step = event.shiftKey ? 40 : 10;
  if (event.key === "ArrowLeft") setSidebarWidth(explorer.offsetWidth - step);
  else if (event.key === "ArrowRight") setSidebarWidth(explorer.offsetWidth + step);
  else return;
  event.preventDefault();
  rememberSidebarWidth();
});

/* ---- Hover docs: the field under the pointer ---- */

let hoverTimer: ReturnType<typeof setTimeout> | undefined;

queryBox.addEventListener("mousemove", (event) => {
  clearTimeout(hoverTimer);
  const { clientX, clientY } = event;
  hoverTimer = setTimeout(() => showHover(clientX, clientY), 150);
});
queryBox.addEventListener("mouseleave", hideHover);

function hideHover() {
  clearTimeout(hoverTimer);
  hoverBox.hidden = true;
}

function showHover(clientX: number, clientY: number) {
  const rect = $("editor").getBoundingClientRect();
  const x = clientX - rect.left;
  const y = clientY - rect.top + queryBox.scrollTop;
  const index = indexAtPoint(x, y);

  const problem = problems.find((p) => index >= p.start && index < p.end);
  if (problem) {
    hoverBox.textContent = "";
    const message = document.createElement("div");
    message.className = "error-message";
    message.textContent = problem.message;
    hoverBox.append(message);
    placeHover(x, y, rect);
    return;
  }

  const info = fieldAt(queryBox.value, index, types, roots);
  const variable = variableAt(queryBox.value, index);
  if (variable) {
    hoverBox.textContent = "";
    const head = document.createElement("div");
    const name = document.createElement("strong");
    name.textContent = variable.name;
    head.append(name, document.createTextNode(": " + variable.type));
    const scope = document.createElement("div");
    scope.className = "doc";
    scope.textContent = "variable";
    hoverBox.append(head, scope);
    placeHover(x, y, rect);
    return;
  }
  if (!info) return hideHover();

  hoverBox.textContent = "";
  const head = document.createElement("div");
  const name = document.createElement("strong");
  name.textContent = info.name;
  head.append(name, document.createTextNode(": " + info.type));
  hoverBox.append(head);
  const parent = document.createElement("div");
  parent.className = "doc";
  parent.textContent = (info.argument ? "argument of " : "on ") + info.parent;
  hoverBox.append(parent);
  if (info.description) {
    const description = document.createElement("div");
    description.className = "doc";
    description.textContent = info.description;
    hoverBox.append(description);
  }
  placeHover(x, y, rect);
}

function placeHover(x: number, y: number, rect: DOMRect) {
  hoverBox.hidden = false;
  hoverBox.style.left = Math.min(x + 14, Math.max(0, rect.width - 260)) + "px";
  hoverBox.style.top = y - queryBox.scrollTop + 22 + "px";
}

function updateSuggestions() {
  const cursor = queryBox.selectionStart;
  const context = completionContext(queryBox.value, cursor, types, roots);
  suggestions = suggestionsFor(context, types);
  suggestionTarget = { start: cursor - context.prefix.length, end: cursor };
  active = 0;
  renderSuggestions(cursor);
}

function renderSuggestions(cursor?: number) {
  suggestBox.textContent = "";
  if (suggestions.length === 0) {
    suggestBox.classList.remove("open");
    return;
  }
  suggestions.forEach((s, index) => {
    const row = document.createElement("div");
    row.setAttribute("role", "option");
    if (index === active) row.classList.add("active");
    row.textContent = s.label;
    const detail = document.createElement("span");
    detail.textContent = s.detail;
    row.appendChild(detail);
    if (s.description) row.title = s.description;
    row.addEventListener("mousedown", (event) => {
      event.preventDefault();
      acceptSuggestion(index);
    });
    suggestBox.appendChild(row);
  });
  const position = caretPosition(cursor === undefined ? queryBox.selectionStart : cursor);
  suggestBox.style.top = position.top + "px";
  suggestBox.style.left = position.left + "px";
  suggestBox.classList.add("open");
  if (suggestBox.children[active]) suggestBox.children[active].scrollIntoView({ block: "nearest" });
}

function acceptSuggestion(index: number) {
  const s = suggestions[index];
  if (!s || !suggestionTarget) return;
  queryBox.setRangeText(s.label, suggestionTarget.start, suggestionTarget.end, "end");
  suggestions = [];
  renderSuggestions();
  refreshEditor();
  queryBox.focus();
}

queryBox.addEventListener("input", () => {
  refreshEditor();
  updateSuggestions();
  syncFromEditor();
  followCaret();
});
queryBox.addEventListener("keyup", followCaret);
queryBox.addEventListener("click", followCaret);
queryBox.addEventListener("scroll", () => {
  refreshEditor();
  renderSuggestions();
});
queryBox.addEventListener("keydown", (event) => {
  if ((event.ctrlKey || event.metaKey) && event.key === "Enter") {
    event.preventDefault();
    runWithChoice();
    return;
  }
  if ((event.ctrlKey || event.metaKey) && event.key === " ") {
    event.preventDefault();
    updateSuggestions();
    return;
  }
  if (event.key === "}" && !event.ctrlKey && !event.metaKey && !event.altKey) {
    event.preventDefault();
    const next = insertClosingBrace(queryBox.value, queryBox.selectionStart, queryBox.selectionEnd);
    queryBox.value = next.text;
    queryBox.setSelectionRange(next.caret, next.caret);
    queryBox.dispatchEvent(new Event("input"));
    return;
  }
  if (event.key === "Enter" && !event.shiftKey && suggestions.length === 0) {
    event.preventDefault();
    const next = newlineWithIndent(queryBox.value, queryBox.selectionStart, queryBox.selectionEnd);
    queryBox.value = next.text;
    queryBox.setSelectionRange(next.caret, next.caret);
    queryBox.dispatchEvent(new Event("input"));
    return;
  }
  if (suggestions.length === 0) return;
  if (event.key === "ArrowDown" || event.key === "ArrowUp") {
    event.preventDefault();
    const step = event.key === "ArrowDown" ? 1 : -1;
    active = (active + step + suggestions.length) % suggestions.length;
    renderSuggestions();
  } else if (event.key === "Enter" || event.key === "Tab") {
    event.preventDefault();
    acceptSuggestion(active);
  } else if (event.key === "Escape") {
    suggestions = [];
    renderSuggestions();
  }
});
queryBox.addEventListener("blur", () => {
  suggestions = [];
  renderSuggestions();
});

/* Any caret move away from the word being completed (mouse, arrow keys, Home, End) closes the list. */
function closeIfCaretMoved() {
  if (!suggestionTarget || suggestions.length === 0) return;
  if (queryBox.selectionStart !== suggestionTarget.end || queryBox.selectionEnd !== suggestionTarget.end) {
    suggestions = [];
    renderSuggestions();
  }
}
document.addEventListener("selectionchange", () => {
  if (document.activeElement === queryBox) closeIfCaretMoved();
});

$("filter").addEventListener("input", renderExplorer);
$("docs-filter").addEventListener("input", renderDocs);

/* Each tab row switches only the panels in its own container (sidebar or bottom pane). */
document.querySelectorAll<HTMLElement>(".tabs").forEach((tabs) => {
  const container = tabs.parentElement as HTMLElement;
  tabs.querySelectorAll<HTMLButtonElement>("button").forEach((button) => {
    button.addEventListener("click", () => {
      tabs.querySelectorAll("button").forEach((b) => b.classList.toggle("on", b === button));
      container.querySelectorAll(":scope > .panel").forEach((panel) =>
        panel.classList.toggle("on", panel.id === "panel-" + button.dataset.tab)
      );
      if (button.dataset.tab === "history") renderHistory();
      if (button.dataset.tab === "docs") renderDocs();
    });
  });
});

/* ---- Docs: every named type with its description and fields ---- */

function renderDocs() {
  const filter = $("docs-filter").value.trim().toLowerCase();
  const container = $("docs");
  container.textContent = "";
  for (const type of types.values()) {
    if (type.name.startsWith("__")) continue;
    const typeMatches = type.name.toLowerCase().includes(filter);
    const fields = (type.fields || []).filter((f) => !filter || typeMatches || f.name.toLowerCase().includes(filter));
    const values = (type.enumValues || []).filter((v) => !filter || typeMatches || v.name.toLowerCase().includes(filter));
    if (filter && !typeMatches && fields.length === 0 && values.length === 0) continue;

    const block = document.createElement("div");
    block.className = "type";
    const heading = document.createElement("h4");
    heading.className = "tok-type";
    heading.textContent = type.kind.toLowerCase() + " " + type.name;
    block.appendChild(heading);
    if (type.description) {
      const desc = document.createElement("p");
      desc.className = "desc";
      desc.textContent = type.description;
      block.appendChild(desc);
    }
    const list = document.createElement("div");
    list.className = "fields";
    for (const f of fields) {
      const args = (f.args || []).map((a) => a.name + ": " + (namedType(a.type) || "")).join(", ");
      const line = document.createElement("div");
      line.innerHTML =
        '<span class="tok-field">' + escapeHtml(f.name) + "</span>" +
        (args ? "(" + escapeHtml(args) + ")" : "") +
        ": " + '<span class="tok-type">' + escapeHtml(namedType(f.type) || "") + "</span>";
      if (f.description) line.title = f.description;
      list.appendChild(line);
    }
    for (const v of values) {
      const line = document.createElement("div");
      line.innerHTML = '<span class="tok-keyword">' + escapeHtml(v.name) + "</span>";
      list.appendChild(line);
    }
    block.appendChild(list);
    container.appendChild(block);
  }
}

/* ---- Last session: the editor, variables and headers, restored after a reload ---- */

const LAST_KEY = "rustgraphile.last";

function saveLast() {
  try {
    localStorage.setItem(
      LAST_KEY,
      JSON.stringify({ query: queryBox.value, variables: $("variables").value, headers: $("headers").value })
    );
  } catch (_) {
    // Storage can be unavailable (private mode); the session is then not kept.
  }
}

function restoreLast() {
  try {
    const saved = JSON.parse(localStorage.getItem(LAST_KEY) || "null");
    if (!saved) return;
    if (typeof saved.query === "string") queryBox.value = saved.query;
    if (typeof saved.variables === "string") $("variables").value = saved.variables;
    if (typeof saved.headers === "string") $("headers").value = saved.headers;
  } catch (_) {
    // A corrupt entry is ignored; the defaults stay.
  }
}

$("variables").addEventListener("input", saveLast);
$("headers").addEventListener("input", saveLast);

/* ---- History: the last successful queries, kept in localStorage ---- */

function loadHistory(): HistoryEntry[] {
  try {
    return JSON.parse(localStorage.getItem(HISTORY_KEY) || "[]") as HistoryEntry[];
  } catch (_) {
    return [];
  }
}

function saveHistory(entry: HistoryEntry) {
  const entries = [entry, ...loadHistory().filter((e) => e.query !== entry.query)].slice(0, 30);
  try {
    localStorage.setItem(HISTORY_KEY, JSON.stringify(entries));
  } catch (_) {
    // Storage can be unavailable (private mode); history is then not kept.
  }
}

function renderHistory() {
  const container = $("history");
  container.textContent = "";
  const entries = loadHistory();
  if (entries.length === 0) {
    container.textContent = "No queries yet.";
    return;
  }
  for (const entry of entries) {
    const row = document.createElement("div");
    row.className = "entry";
    const when = document.createElement("small");
    when.textContent = new Date(entry.at).toLocaleString();
    const body = document.createElement("pre");
    body.innerHTML = highlightGraphQL(entry.query);
    row.appendChild(when);
    row.appendChild(body);
    row.addEventListener("click", () => {
      queryBox.value = entry.query;
      $("variables").value = entry.variables || "{}";
      refreshEditor();
      document.querySelector<HTMLButtonElement>('.tabs button[data-tab="variables"]')?.click();
      queryBox.focus();
    });
    container.appendChild(row);
  }
}

/* ---- Requests ---- */

function parseJsonObject(text: string, label: string): Record<string, unknown> {
  const value: unknown = text.trim() === "" ? {} : JSON.parse(text);
  if (value === null || typeof value !== "object" || Array.isArray(value)) {
    throw new Error(label + " must be a JSON object");
  }
  return value as Record<string, unknown>;
}

function showResponse(status: number, text: string) {
  let pretty = text;
  try {
    pretty = JSON.stringify(JSON.parse(text), null, 2);
  } catch (_) {
    // Non-JSON responses are shown as-is.
  }
  $("results").innerHTML = escapeHtml("HTTP " + status + "\n") + highlightJson(pretty);
}

async function run(query: string, operationName: string | undefined) {
  setStatus("");
  syncSessionHeader();
  let variables: Record<string, unknown>;
  let headerValues: Record<string, unknown>;
  try {
    variables = parseJsonObject($("variables").value, "Variables");
    headerValues = parseJsonObject($("headers").value, "Headers");
  } catch (err) {
    setStatus((err as Error).message);
    return;
  }
  const targets = uploadTargets(query, types);
  const attached = targets.filter((t) => selectedFiles.has(t.path)).map((t) => t.path);
  const missing = targets.filter((t) => t.required && !selectedFiles.has(t.path));
  if (missing.length) {
    setStatus("Choose a file for " + missing.map((t) => "$" + t.path).join(", "));
    return;
  }
  const headers: Record<string, string> = {};
  for (const [name, value] of Object.entries(headerValues)) {
    headers[name] = String(value);
  }
  let body: BodyInit;
  if (attached.length) {
    // Files go in a multipart request, which sets its own Content-Type.
    body = multipartBody(query, variables, operationName, attached);
  } else {
    headers["Content-Type"] = "application/json";
    body = JSON.stringify({ query, variables, operationName });
  }
  $("results").textContent = "Running…";
  try {
    const response = await fetch(ENDPOINT, { method: "POST", headers, body });
    showResponse(response.status, await response.text());
    saveHistory({ query: queryBox.value, variables: $("variables").value, at: new Date().toISOString() });
  } catch (err) {
    $("results").textContent = "Request failed: " + (err as Error).message;
  }
}

/* ---- File uploads: a file picker for each `$name: Upload` variable and, with the `uploads` plugin, for each
   binary field of a mutation input variable (`$input.attachment.content`). With a file chosen, the request
   follows the GraphQL multipart request spec: `operations`, then `map`, then one part per file. ---- */

/** The chosen files, keyed by their path in the variables. */
const selectedFiles = new Map<string, File>();

function renderUploadPickers() {
  const paths = uploadTargets(queryBox.value, types).map((t) => t.path);
  const container = $("uploads");
  const key = paths.join(",");
  if (container.dataset.paths === key) return;
  container.dataset.paths = key;
  for (const path of [...selectedFiles.keys()]) {
    if (!paths.includes(path)) selectedFiles.delete(path);
  }
  container.replaceChildren(
    ...paths.map((path) => {
      const row = document.createElement("label");
      const name = document.createElement("code");
      name.textContent = "$" + path;
      row.append(name);
      const input = document.createElement("input");
      input.type = "file";
      input.dataset.path = path;
      input.addEventListener("change", () => {
        const file = input.files?.[0];
        if (file) selectedFiles.set(path, file);
        else selectedFiles.delete(path);
      });
      row.append(input);
      return row;
    })
  );
}

function multipartBody(query: string, variables: Record<string, unknown>, operationName: string | undefined, paths: string[]): FormData {
  const operations = { query, variables: withFilePlaceholders(variables, paths), operationName };
  const map: Record<string, string[]> = {};
  paths.forEach((path, index) => {
    map[index] = ["variables." + path];
  });
  const form = new FormData();
  form.append("operations", JSON.stringify(operations));
  form.append("map", JSON.stringify(map));
  paths.forEach((path, index) => {
    const file = selectedFiles.get(path) as File;
    form.append(String(index), file, file.name);
  });
  return form;
}

/* Sends one operation on its own: queries and mutations over HTTP, subscriptions over WebSocket. */
function runOperation(operation: Operation | null) {
  const text = queryBox.value;
  if (!operation) {
    run(text, undefined);
    return;
  }
  const source = operationSource(text, operation);
  const operationName = operation.name || undefined;
  if (operation.type === "subscription") {
    let variables: Record<string, unknown>;
    try {
      variables = parseJsonObject($("variables").value, "Variables");
    } catch (err) {
      setStatus((err as Error).message);
      return;
    }
    runSubscription(source, variables, operationName);
  } else {
    run(source, operationName);
  }
}

let liveSocket: WebSocket | null = null;

/* Streams a subscription over graphql-transport-ws, appending each event to the results. */
function runSubscription(query: string, variables: Record<string, unknown>, operationName: string | undefined) {
  stopSubscription();
  // A browser cannot set headers on a WebSocket, so the Headers panel goes in the connection_init
  // payload, where the server reads Authorization.
  let initPayload: Record<string, unknown>;
  try {
    syncSessionHeader();
    initPayload = parseJsonObject($("headers").value || "{}", "Headers");
  } catch (err) {
    setStatus((err as Error).message);
    return;
  }
  const results = $("results");
  results.textContent = "Subscribing…\n";
  const scheme = location.protocol === "https:" ? "wss:" : "ws:";
  const socket = new WebSocket(scheme + "//" + location.host + "/graphql/ws", "graphql-transport-ws");
  liveSocket = socket;
  setStatus("live (Esc to stop)");
  socket.addEventListener("open", () => socket.send(JSON.stringify({ type: "connection_init", payload: initPayload })));
  socket.addEventListener("message", (event) => {
    const message = JSON.parse(event.data);
    if (message.type === "connection_ack") {
      socket.send(JSON.stringify({ id: "1", type: "subscribe", payload: { query, variables, operationName } }));
    } else if (message.type === "next") {
      results.textContent += JSON.stringify(message.payload, null, 2) + "\n";
    } else if (message.type === "error") {
      results.textContent += "error: " + JSON.stringify(message.payload, null, 2) + "\n";
    } else if (message.type === "complete") {
      results.textContent += "— complete\n";
      socket.close();
    }
  });
  socket.addEventListener("error", () => setStatus("WebSocket failed"));
  socket.addEventListener("close", () => {
    if (liveSocket === socket) {
      liveSocket = null;
      setStatus("");
    }
  });
}

function stopSubscription() {
  if (!liveSocket) return;
  const socket = liveSocket;
  liveSocket = null;
  socket.close();
  setStatus("");
}

/* Runs the only operation directly. With several, a menu lists them and the chosen one runs. */
function runWithChoice() {
  const operations = definitionsOf(queryBox.value).operations;
  if (operations.length <= 1) {
    runOperation(operations[0] ?? null);
    return;
  }
  const menu = $("operations");
  menu.textContent = "";
  for (const op of operations) {
    const choice = document.createElement("button");
    choice.type = "button";
    choice.setAttribute("role", "menuitem");
    choice.textContent = op.type + " " + (op.name || "(anonymous)");
    choice.addEventListener("click", () => {
      hideOperationMenu();
      runOperation(op);
    });
    menu.append(choice);
  }
  menu.hidden = false;
  menu.querySelector<HTMLButtonElement>("button")?.focus();
}

function hideOperationMenu() {
  $("operations").hidden = true;
}

document.addEventListener("click", (event) => {
  if (!$("operations").contains(event.target as Node) && event.target !== $("run")) hideOperationMenu();
});
document.addEventListener("keydown", (event) => {
  if (event.key === "Escape") {
    hideOperationMenu();
    stopSubscription();
  }
});

$("run").addEventListener("click", runWithChoice);
$("prettify").addEventListener("click", () => {
  queryBox.value = formatQuery(queryBox.value);
  refreshEditor();
});

/* ---- Theme: light or dark, remembered in localStorage. Without a choice, follow the OS. ---- */
const THEME_KEY = "rustgraphile.theme";

function applyTheme(theme: string) {
  document.documentElement.dataset.theme = theme;
  const dark = theme === "dark";
  $("theme").textContent = dark ? "Light mode" : "Dark mode";
  $("theme").setAttribute("aria-pressed", String(dark));
}

function initialTheme() {
  const saved = localStorage.getItem(THEME_KEY);
  if (saved === "light" || saved === "dark") return saved;
  return matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
}

$("theme").addEventListener("click", () => {
  const next = document.documentElement.dataset.theme === "dark" ? "light" : "dark";
  localStorage.setItem(THEME_KEY, next);
  applyTheme(next);
});
applyTheme(initialTheme());

/* ---- Login: OpenID Connect with PKCE, when the server has --oidc-issuer ---- */

const AUTH_KEY = "rustgraphile.auth";
const PKCE_KEY = "rustgraphile.pkce";

/** The OpenID Connect endpoints and client settings served at /auth-config. */
interface AuthConfig {
  authorizationEndpoint: string;
  tokenEndpoint: string;
  clientId: string;
  scope: string;
  token: string;
}

let authConfig: AuthConfig | null = null;

function redirectUri() {
  return location.origin + location.pathname;
}

function currentToken() {
  try {
    return liveToken(JSON.parse(sessionStorage.getItem(AUTH_KEY) || "null"));
  } catch {
    return null;
  }
}

/** Writes the session's bearer token into the Headers panel, or removes it when there is no session. */
function syncSessionHeader() {
  let headers: Record<string, unknown>;
  try {
    headers = parseJsonObject($("headers").value || "{}", "Headers");
  } catch {
    return; // Leave invalid JSON for the user to fix; running a request reports it.
  }
  const next = applySessionToken(headers, currentToken());
  const text = JSON.stringify(next, null, 2);
  if (text === JSON.stringify(headers, null, 2)) return;
  $("headers").value = text;
  saveLast();
}

function renderLogin() {
  const token = currentToken();
  $("login").hidden = !authConfig || Boolean(token);
  $("logout").hidden = !token;
  $("login-status").textContent = token ? "Logged in" : "";
  syncSessionHeader();
}

async function startLogin() {
  if (!authConfig) return;
  const verifier = randomString(48);
  const state = randomString(16);
  sessionStorage.setItem(PKCE_KEY, JSON.stringify({ state, verifier }));
  location.assign(
    loginUrl({
      authorizationEndpoint: authConfig.authorizationEndpoint,
      clientId: authConfig.clientId,
      redirectUri: redirectUri(),
      scope: authConfig.scope,
      state,
      challenge: await pkceChallenge(verifier),
    }),
  );
}

/** Completes a login when the identity provider sent the user back with a code. */
async function finishLogin() {
  if (!authConfig) return;
  const params = new URLSearchParams(location.search);
  const code = params.get("code");
  if (!code) return;
  history.replaceState(null, "", location.pathname);
  const pending = JSON.parse(sessionStorage.getItem(PKCE_KEY) || "null");
  sessionStorage.removeItem(PKCE_KEY);
  if (!pending || pending.state !== params.get("state")) {
    setStatus("Login failed: the state did not match. Try again.");
    return;
  }
  const response = await fetch(authConfig.tokenEndpoint, {
    method: "POST",
    headers: { "Content-Type": "application/x-www-form-urlencoded" },
    body: tokenRequestBody({
      code,
      redirectUri: redirectUri(),
      clientId: authConfig.clientId,
      verifier: pending.verifier,
    }),
  });
  const tokens = response.ok ? await response.json() : null;
  const token = tokens && tokens[authConfig.token];
  if (!token) {
    setStatus("Login failed: the token endpoint answered " + response.status + ".");
    return;
  }
  sessionStorage.setItem(
    AUTH_KEY,
    JSON.stringify({ token, expiresAt: Date.now() + (tokens.expires_in || 300) * 1000 }),
  );
}

async function initLogin() {
  try {
    const response = await fetch("/auth-config");
    if (response.ok) authConfig = await response.json();
  } catch {
    authConfig = null;
  }
  if (authConfig) {
    try {
      await finishLogin();
    } catch (err) {
      setStatus("Login failed: " + (err as Error).message);
    }
  }
  renderLogin();
}

$("login").addEventListener("click", () => {
  startLogin().catch((err) => setStatus("Login failed: " + err.message));
});
$("logout").addEventListener("click", () => {
  sessionStorage.removeItem(AUTH_KEY);
  renderLogin();
});

restoreLast();
refreshEditor();
loadSchema();
followSchemaReloads();
initLogin();
