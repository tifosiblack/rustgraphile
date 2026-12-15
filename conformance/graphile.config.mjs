// Configuration for the PostGraphile CLI in `docs/deviations.md`: the Amber preset plus the presets
// matching `RG_PLUGINS` (Rustgraphile's default plugins when unset).
import { pluginsFromEnv, presetFor } from "./presets.mjs";

export default presetFor(pluginsFromEnv());
