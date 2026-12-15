// File uploads: where a query can take a file, and the variables of the multipart request. Pure logic; the
// pickers live in app.ts.
import type { TypeMap, TypeRef } from "./schema.ts";

/** A place in the variables that takes a file: `file` for `$file: Upload`, `input.attachment.content` inside one. */
export interface UploadTarget {
  path: string;
  /** A `$name: Upload` variable, which has no other value: running without its file is refused. */
  required: boolean;
}

const DECLARATION = /\$([_A-Za-z][_0-9A-Za-z]*)\s*:\s*(\[?)\s*([_A-Za-z][_0-9A-Za-z]*)/g;

function unwrap(ref: TypeRef): { name: string | null; list: boolean } {
  let list = false;
  let current: TypeRef | null = ref;
  while (current && current.kind !== "SCALAR" && current.kind !== "INPUT_OBJECT" && current.kind !== "ENUM") {
    if (current.kind === "LIST") list = true;
    current = current.ofType;
  }
  return { name: current ? current.name : null, list };
}

/** Input objects a mutation writes. Filters and conditions also have binary fields, but they do not take files. */
function writesRows(name: string): boolean {
  return name.endsWith("Input") || name.endsWith("Patch");
}

/**
 * The variables of `text` that take a file, and the binary fields of its input-object variables. Only with the
 * `uploads` plugin, which declares `Upload`: a `bytea` field (`Base64EncodedBinary`) of a mutation input then
 * accepts a file too. Lists are left out.
 */
export function uploadTargets(text: string, types: TypeMap): UploadTarget[] {
  const uploads = types.has("Upload");
  const targets = new Map<string, UploadTarget>();
  const takesFile = (name: string) => name === "Upload" || (uploads && name === "Base64EncodedBinary");

  const walk = (typeName: string, path: string, seen: Set<string>) => {
    const fields = types.get(typeName)?.inputFields || [];
    for (const field of fields) {
      const { name, list } = unwrap(field.type);
      if (list || !name) continue;
      const fieldPath = path + "." + field.name;
      if (takesFile(name)) {
        targets.set(fieldPath, { path: fieldPath, required: false });
      } else if (types.get(name)?.kind === "INPUT_OBJECT" && writesRows(name) && !seen.has(name)) {
        walk(name, fieldPath, new Set([...seen, name]));
      }
    }
  };

  for (const match of text.matchAll(DECLARATION)) {
    const [, variable, list, typeName] = match;
    if (list) continue;
    if (typeName === "Upload" && uploads) {
      targets.set(variable, { path: variable, required: true });
    } else if (uploads && types.get(typeName)?.kind === "INPUT_OBJECT" && writesRows(typeName)) {
      walk(typeName, variable, new Set([typeName]));
    }
  }
  return [...targets.values()];
}

/** The variables to send with files: each attached path is `null`, as the multipart spec requires. */
export function withFilePlaceholders(variables: Record<string, unknown>, paths: string[]): Record<string, unknown> {
  const result = structuredClone(variables);
  for (const path of paths) {
    const keys = path.split(".");
    let node: Record<string, unknown> = result;
    for (const key of keys.slice(0, -1)) {
      const next = node[key];
      if (!next || typeof next !== "object" || Array.isArray(next)) node[key] = {};
      node = node[key] as Record<string, unknown>;
    }
    node[keys[keys.length - 1]] = null;
  }
  return result;
}
