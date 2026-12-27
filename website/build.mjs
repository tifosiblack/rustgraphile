// Builds the Rustgraphile website into website/dist from README.md and docs/*.md.
// Internal links between the Markdown files are rewritten to the generated pages, and the build
// fails if an internal link does not point at a generated page.

import { marked } from "marked";
import { copyFile, mkdir, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const root = join(here, "..");
const out = join(here, "dist");

// The docs in reading order. Each page's file name is also its URL.
const DOC_ORDER = [
  "quickstart",
  "configuration",
  "smart-tags",
  "plugins",
  "typescript-plugins",
  "uploads",
  "migration",
  "deviations",
  "production",
  "benchmarks",
  "docker",
];

const titleOf = (markdown, fallback) => {
  const heading = markdown.match(/^# (.+)$/m);
  return heading ? heading[1].trim() : fallback;
};

const pages = [];
const readme = await readFile(join(root, "README.md"), "utf8");
pages.push({ slug: "index", title: "Rustgraphile", markdown: readme, section: "Overview" });
for (const slug of DOC_ORDER) {
  const markdown = await readFile(join(root, "docs", `${slug}.md`), "utf8");
  pages.push({ slug, title: titleOf(markdown, slug), markdown, section: "Documentation" });
}
const listed = new Set(DOC_ORDER);
for (const file of await readdir(join(root, "docs"))) {
  const slug = file.replace(/\.md$/, "");
  if (file.endsWith(".md") && !listed.has(slug)) {
    throw new Error(`docs/${file} is not in DOC_ORDER, so it would not be published`);
  }
}

// `docs/foo.md`, `foo.md` and `README.md` become the generated page names.
const rewriteLink = (href) => {
  if (href === "README.md" || href === "../README.md") return "index.html";
  const doc = href.match(/^(?:docs\/)?([a-z-]+)\.md(#[\w-]+)?$/);
  if (doc) return `${doc[1]}.html${doc[2] ?? ""}`;
  return href;
};

const renderBody = (markdown) =>
  marked.parse(markdown, { gfm: true }).replace(/href="([^"]+)"/g, (_, href) => {
    return `href="${rewriteLink(href)}"`;
  });

const nav = (current) => {
  const items = pages
    .map((page) => {
      const active = page.slug === current ? ' aria-current="page"' : "";
      return `<li><a href="${page.slug === "index" ? "index.html" : `${page.slug}.html`}"${active}>${page.title}</a></li>`;
    })
    .join("\n        ");
  return `<ul>\n        ${items}\n      </ul>`;
};

const layout = (page, body) => `<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>${page.title} · Rustgraphile</title>
  <link rel="stylesheet" href="style.css">
</head>
<body>
  <header class="top">
    <a class="brand" href="index.html">Rustgraphile</a>
    <a href="https://www.graphile.org/postgraphile/" rel="noopener">PostGraphile v5 compatible</a>
  </header>
  <div class="layout">
    <nav class="side" aria-label="Documentation">
      ${nav(page.slug)}
    </nav>
    <main>
${body}
    </main>
  </div>
</body>
</html>
`;

await rm(out, { recursive: true, force: true });
await mkdir(out, { recursive: true });
await copyFile(join(here, "style.css"), join(out, "style.css"));

const generated = new Set(pages.map((p) => (p.slug === "index" ? "index.html" : `${p.slug}.html`)));
const broken = [];
for (const page of pages) {
  const body = renderBody(page.markdown);
  for (const [, href] of body.matchAll(/href="([^"]+)"/g)) {
    const isExternal = /^[a-z]+:/i.test(href) || href.startsWith("#");
    const target = href.split("#")[0];
    if (!isExternal && target && !generated.has(target)) broken.push(`${page.slug}: ${href}`);
  }
  const file = page.slug === "index" ? "index.html" : `${page.slug}.html`;
  await writeFile(join(out, file), layout(page, body));
}

if (broken.length) {
  console.error("broken internal links:\n  " + broken.join("\n  "));
  process.exit(1);
}
console.log(`built ${pages.length} pages into ${out}`);
