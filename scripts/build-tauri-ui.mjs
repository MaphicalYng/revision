#!/usr/bin/env node
/**
 * Generate the static documents embedded by the Tauri desktop app.
 *
 * The desktop shell must serve the same UI as the web build without a second
 * copy of the page template:
 *
 * - `index.html` is `renderPage()` from `src/page.ts`, and is asserted to be
 *   byte-identical to `crates/revision-api/assets/page.html.inc`, so the two
 *   transports can never drift;
 * - `welcome.html` is `renderWelcomePage()` from `src/desktop/welcome.ts`.
 *
 * Both outputs live in `apps/desktop/ui/` and are generated, never edited by
 * hand (`--check` is the CI/release gate). Tauri uses that directory as
 * `frontendDist`; the Rust protocol embeds `welcome.html` with `include_str!`.
 *
 * Requires `npm run build` first: it compiles `src/` to `dist/` and refreshes
 * the embeddable page asset.
 */

import { readFileSync, writeFileSync, mkdirSync } from "node:fs";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("..", import.meta.url));
const check = process.argv.includes("--check");

async function load(relative) {
  try {
    return await import(new URL(relative, import.meta.url));
  } catch (error) {
    console.error(
      `build-tauri-ui: cannot load ${relative} (${error.code ?? error.message}); run "npm run build" first`,
    );
    process.exit(1);
  }
}

const { renderPage } = await load("../dist/page.js");
const { renderWelcomePage } = await load("../dist/desktop/welcome.js");

const page = renderPage();
const welcome = renderWelcomePage();

const embeddedPath = `${root}crates/revision-api/assets/page.html.inc`;
let embedded = "";
try {
  embedded = readFileSync(embeddedPath, "utf8");
} catch {
  console.error("build-tauri-ui: missing crates/revision-api/assets/page.html.inc; run \"npm run build\"");
  process.exit(1);
}
if (embedded !== page) {
  console.error(
    "build-tauri-ui: crates/revision-api/assets/page.html.inc is stale; run \"npm run build\"",
  );
  process.exit(1);
}
if (welcome.includes("<script src=") || welcome.includes("http://") || welcome.includes("https://")) {
  console.error("build-tauri-ui: the welcome page must stay self-contained");
  process.exit(1);
}
if (!page.includes("highlight.js") && !page.includes("hljs")) {
  console.error("build-tauri-ui: the page lost its vendored highlighter");
  process.exit(1);
}

const uiDirectory = `${root}apps/desktop/ui`;
const targets = [
  ["index.html", page],
  ["welcome.html", welcome],
];

if (check) {
  let stale = false;
  for (const [name, contents] of targets) {
    let current = "";
    try {
      current = readFileSync(`${uiDirectory}/${name}`, "utf8");
    } catch {
      console.error(`build-tauri-ui: missing apps/desktop/ui/${name}`);
      stale = true;
      continue;
    }
    if (current !== contents) {
      console.error(`build-tauri-ui: apps/desktop/ui/${name} is stale`);
      stale = true;
    }
  }
  if (stale) {
    console.error('build-tauri-ui: run "node scripts/build-tauri-ui.mjs"');
    process.exit(1);
  }
  console.log("build-tauri-ui: desktop documents are current");
  process.exit(0);
}

mkdirSync(uiDirectory, { recursive: true });
for (const [name, contents] of targets) {
  writeFileSync(`${uiDirectory}/${name}`, contents);
  console.log(
    `build-tauri-ui: wrote apps/desktop/ui/${name} (${Buffer.byteLength(contents)} bytes)`,
  );
}
