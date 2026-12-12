#!/usr/bin/env node
/**
 * Generate the HTML asset that `revision-api` embeds with `include_str!`.
 *
 * The Web UI stays a single TypeScript template (`src/page.ts`); this script
 * renders it through the compiled module so the native binary can serve the
 * exact same document without Node at runtime. `--check` fails when the
 * checked-in asset is stale (CI / release gate).
 */

import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

// Load the compiled template lazily so a missing `dist/` produces a release
// gate message instead of a raw module-resolution stack trace.
let renderPage;
try {
  ({ renderPage } = await import("../dist/page.js"));
} catch (error) {
  console.error(
    `build-page: cannot load dist/page.js (${error.code ?? error.message}); run "npm run build" first`,
  );
  process.exit(1);
}

const target = fileURLToPath(
  new URL("../crates/revision-api/assets/page.html.inc", import.meta.url),
);
const html = renderPage();
const check = process.argv.includes("--check");

if (check) {
  let current = "";
  try {
    current = readFileSync(target, "utf8");
  } catch {
    console.error(`build-page: missing ${target}; run "node scripts/build-page.mjs"`);
    process.exit(1);
  }
  if (current !== html) {
    console.error(
      "build-page: crates/revision-api/assets/page.html.inc is stale; run \"node scripts/build-page.mjs\"",
    );
    process.exit(1);
  }
  console.log("build-page: embedded page is current");
  process.exit(0);
}

writeFileSync(target, html);
console.log(`build-page: wrote ${target} (${Buffer.byteLength(html)} bytes)`);
