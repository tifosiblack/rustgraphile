import { defineConfig } from "@rsbuild/core";
import { pluginTailwindcss } from "@rsbuild/plugin-tailwindcss";

// One self-contained page: scripts and styles are inlined, so the server
// can embed `dist/index.html` without serving any other asset.
export default defineConfig({
  plugins: [pluginTailwindcss()],
  source: {
    entry: { index: "./src/index.ts" },
  },
  html: {
    template: "./src/index.html",
    // Inline scripts ignore `defer`, so the script must come after the markup it uses.
    inject: "body",
  },
  output: {
    distPath: { root: "dist" },
    inlineScripts: true,
    inlineStyles: true,
  },
});
