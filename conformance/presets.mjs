// The PostGraphile presets the conformance scripts compare against. Each Rustgraphile plugin with a
// community counterpart maps to that plugin's preset, so both servers run the same set.

import { PostGraphileAmberPreset } from "postgraphile/presets/amber";
import { PostGraphileConnectionFilterPreset } from "postgraphile-plugin-connection-filter";
import { PgManyToManyPreset } from "@graphile-contrib/pg-many-to-many";
import { PgSimplifyInflectionPreset } from "@graphile/simplify-inflection";
import { PgAggregatesPreset } from "@graphile/pg-aggregates";
import { PgOrderByRelatedPlugin } from "@graphile-contrib/pg-order-by-related";
import { PgOmitArchivedPlugin } from "@graphile-contrib/pg-omit-archived";

export const PLUGIN_PRESETS = {
  filter: PostGraphileConnectionFilterPreset,
  "many-to-many": PgManyToManyPreset,
  "simplify-inflection": PgSimplifyInflectionPreset,
  aggregates: PgAggregatesPreset,
  "order-by-related": { plugins: [PgOrderByRelatedPlugin] },
  // The fixture marks archived rows with `archived_at`, which Rustgraphile detects by name.
  "omit-archived": { plugins: [PgOmitArchivedPlugin], schema: { pgArchivedColumnName: "archived_at" } },
};

/// Rustgraphile's default `--plugins`.
export const DEFAULT_PLUGINS = ["filter", "many-to-many"];

/// The plugin names in `RG_PLUGINS` (comma-separated, may be empty), or the defaults.
export function pluginsFromEnv() {
  const value = process.env.RG_PLUGINS;
  if (value === undefined) return DEFAULT_PLUGINS;
  return value.split(",").map((name) => name.trim()).filter(Boolean);
}

export function presetFor(plugins) {
  const extras = plugins.map((name) => {
    const preset = PLUGIN_PRESETS[name];
    if (!preset) throw new Error(`no PostGraphile counterpart for plugin "${name}"`);
    return preset;
  });
  return { extends: [PostGraphileAmberPreset, ...extras] };
}
