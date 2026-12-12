#!/usr/bin/env node
/**
 * Keep every published version in lockstep with package.json, which is the
 * single manual input (edit it, run `npm run version:sync`, commit the result).
 *
 * Surfaces kept in step:
 *   - root package.json `optionalDependencies`: the exact `@maphicalyng/revision-*`
 *     platform pins (a platform dependency must never drift from the root
 *     version, or installation picks a mismatched native binary);
 *   - the four npm/<platform>/package.json manifests;
 *   - package-lock.json: top-level version, packages[""] version, the root
 *     optional pins, and every platform node_modules entry with its `resolved`
 *     tarball URL;
 *   - the Cargo workspace `[workspace.package] version`;
 *   - apps/desktop/src-tauri/tauri.conf.json, when it exists.
 *
 * `--check` verifies without writing anything and exits non-zero on the first
 * inconsistency; it is the release gate wired into `prepublishOnly`. Both modes
 * are idempotent and preserve the existing formatting of hand-maintained
 * manifests: version values are substituted in place, never re-serialized.
 */

import { readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = fileURLToPath(new URL("../", import.meta.url));
const PLATFORM_SCOPE = "@maphicalyng/revision-";
const check = process.argv.includes("--check");

/** Version-bearing surfaces that disagree with the root version. */
const drift = [];
/** Structural defects that a version bump cannot fix and must fail both modes. */
const problems = [];
/** Files this run actually wrote (always empty under --check). */
const written = new Set();

const rel = (file) => path.relative(ROOT, file);
const exists = (file) => statSync(file, { throwIfNoEntry: false }) !== undefined;
const escapeRegExp = (value) => value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

function readJson(file) {
  const text = readFileSync(file, "utf8");
  try {
    return { text, data: JSON.parse(text) };
  } catch (error) {
    problems.push(`${rel(file)}: invalid JSON (${error.message})`);
    return null;
  }
}

function record(file, detail) {
  drift.push(`${rel(file)}: ${detail}`);
}

/**
 * Replace a value only when the file needs it. `--check` reports the drift but
 * never touches the tree.
 */
function commit(file, next, detail) {
  if (readFileSync(file, "utf8") === next) return false;
  record(file, detail);
  if (!check) {
    writeFileSync(file, next);
    written.add(rel(file));
  }
  return true;
}

/**
 * Offsets of every top-level string property value, keyed by property name.
 * Tracks braces and brackets so nested keys are never mistaken for top-level
 * ones, and skips string contents (including escapes).
 */
function topLevelStringSpans(text) {
  const spans = new Map();
  const stack = [];
  let inString = false;
  let escaped = false;
  let tokenStart = -1;
  let pendingKey = null;

  for (let index = 0; index < text.length; index += 1) {
    const char = text[index];
    if (inString) {
      if (escaped) escaped = false;
      else if (char === "\\") escaped = true;
      else if (char === '"') {
        inString = false;
        if (stack.length === 1 && stack[0] === "{") {
          if (pendingKey === null) pendingKey = text.slice(tokenStart + 1, index);
          else {
            spans.set(pendingKey, { start: tokenStart + 1, end: index });
            pendingKey = null;
          }
        }
      }
      continue;
    }
    if (char === '"') {
      inString = true;
      tokenStart = index;
    } else if (char === "{" || char === "[") {
      stack.push(char);
      pendingKey = null;
    } else if (char === "}" || char === "]") {
      stack.pop();
      pendingKey = null;
    } else if (char === ",") {
      pendingKey = null;
    }
  }
  return spans;
}

/** Replace one top-level string value in place; returns null when absent. */
function setTopLevelString(text, key, value) {
  const span = topLevelStringSpans(text).get(key);
  if (!span) return null;
  const encoded = JSON.stringify(value).slice(1, -1);
  if (text.slice(span.start, span.end) === encoded) return text;
  return text.slice(0, span.start) + encoded + text.slice(span.end);
}

/** Re-serialize a JSON document using the indentation and EOL it already had. */
function serializeLike(original, data) {
  const indent = /^\{\r?\n([ \t]+)"/.exec(original)?.[1] ?? "  ";
  const eol = original.includes("\r\n") ? "\r\n" : "\n";
  let out = JSON.stringify(data, null, indent);
  if (eol !== "\n") out = out.replace(/\n/g, eol);
  if (original.endsWith(eol)) out += eol;
  return out;
}

/** Replace the version inside a `<pkg>-<version>.tgz` tarball URL. */
function repinResolved(resolved, name, version) {
  // Anchor on the unscoped package name: the version segment itself may hold
  // hyphens (prereleases), so a generic "last hyphen" rewrite would corrupt it.
  const base = name.slice(name.lastIndexOf("/") + 1);
  const pattern = new RegExp(`(${escapeRegExp(base)}-)[^/]+\\.tgz$`);
  return resolved.replace(pattern, `$1${version}.tgz`);
}

// ---------------------------------------------------------------------------
// 1. Root package.json is the source of truth.
// ---------------------------------------------------------------------------

const rootManifestPath = path.join(ROOT, "package.json");
const rootManifest = readJson(rootManifestPath);
if (!rootManifest) {
  console.error(problems.join("\n"));
  console.error("sync-version: root package.json is unreadable");
  process.exit(1);
}

const version = rootManifest.data.version;
if (typeof version !== "string" || !/^\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?$/.test(version)) {
  console.error(`sync-version: package.json version ${JSON.stringify(version)} is not semver`);
  process.exit(1);
}

// ---------------------------------------------------------------------------
// 2. Discover the platform packages that must stay pinned to `version`.
// ---------------------------------------------------------------------------

const platformPackages = [];
const npmDir = path.join(ROOT, "npm");
if (exists(npmDir)) {
  for (const entry of readdirSync(npmDir).sort()) {
    const directory = path.join(npmDir, entry);
    if (!statSync(directory).isDirectory()) continue;
    const manifest = path.join(directory, "package.json");
    if (!exists(manifest)) continue;
    const parsed = readJson(manifest);
    if (!parsed) continue;
    const name = parsed.data.name;
    if (typeof name !== "string" || !name.startsWith(PLATFORM_SCOPE)) {
      problems.push(`${rel(manifest)}: name is not a ${PLATFORM_SCOPE}* package`);
      continue;
    }
    platformPackages.push({ directory, manifest, name, parsed });
  }
}

const platformNames = new Set(platformPackages.map((platform) => platform.name));

// ---------------------------------------------------------------------------
// 3. Root optionalDependencies: the exact platform pins.
// ---------------------------------------------------------------------------

const optionalDependencies = rootManifest.data.optionalDependencies;
if (!optionalDependencies || typeof optionalDependencies !== "object") {
  problems.push(
    'package.json: optionalDependencies is missing; the four platform packages must be pinned there',
  );
} else {
  let next = rootManifest.text;
  for (const { name } of platformPackages) {
    if (!(name in optionalDependencies)) {
      problems.push(`package.json: optionalDependencies has no pin for ${name}`);
      continue;
    }
    const pattern = new RegExp(`("${escapeRegExp(name)}"\\s*:\\s*")([^"]*)(")`, "g");
    const matches = [...next.matchAll(pattern)];
    if (matches.length !== 1) {
      problems.push(
        `package.json: expected exactly one optionalDependencies pin for ${name}, found ${matches.length}`,
      );
      continue;
    }
    const current = matches[0][2];
    if (current === version) continue;
    next = next.replace(pattern, `$1${version}$3`);
    record(rootManifestPath, `optionalDependencies.${name} is ${current}, expected ${version}`);
  }
  for (const name of Object.keys(optionalDependencies)) {
    if (name.startsWith(PLATFORM_SCOPE) && !platformNames.has(name)) {
      problems.push(
        `package.json: optionalDependencies pins ${name}, but no such package exists under npm/`,
      );
    }
  }
  if (next !== rootManifest.text && !check) {
    writeFileSync(rootManifestPath, next);
    written.add(rel(rootManifestPath));
  }
}

// ---------------------------------------------------------------------------
// 4. npm platform manifests: an exact version, never a range.
// ---------------------------------------------------------------------------

for (const { manifest, parsed } of platformPackages) {
  const current = parsed.data.version;
  if (typeof current !== "string") {
    problems.push(`${rel(manifest)}: no version field`);
    continue;
  }
  const next = setTopLevelString(parsed.text, "version", version);
  if (next === null) {
    problems.push(`${rel(manifest)}: no top-level version property`);
    continue;
  }
  commit(manifest, next, `version is ${current}, expected ${version}`);
}

// ---------------------------------------------------------------------------
// 5. Cargo workspace version.
// ---------------------------------------------------------------------------

const cargoPath = path.join(ROOT, "Cargo.toml");
if (exists(cargoPath)) {
  const cargo = readFileSync(cargoPath, "utf8");
  const workspaceVersion = /(\[workspace\.package\][^[]*?\bversion\s*=\s*")([^"]*)(")/s;
  const match = cargo.match(workspaceVersion);
  if (!match) {
    problems.push("Cargo.toml: no [workspace.package] version");
  } else if (match[2] === version) {
    // already in step
  } else {
    commit(
      cargoPath,
      cargo.replace(workspaceVersion, `$1${version}$3`),
      `workspace.package.version is ${match[2]}, expected ${version}`,
    );
  }
}

// ---------------------------------------------------------------------------
// 6. package-lock.json: root entry, platform pins, platform entries, resolved.
// ---------------------------------------------------------------------------

const lockPath = path.join(ROOT, "package-lock.json");
if (exists(lockPath)) {
  const lock = readJson(lockPath);
  if (lock) {
    const { data } = lock;
    const rootPackage = data.packages?.[""];
    if (!rootPackage || typeof rootPackage !== "object") {
      problems.push('package-lock.json: no packages[""] entry');
    }

    if (data.version !== version) {
      record(lockPath, `version is ${data.version}, expected ${version}`);
      data.version = version;
    }
    if (rootPackage) {
      if (rootPackage.version !== version) {
        record(lockPath, `packages[""].version is ${rootPackage.version}, expected ${version}`);
        rootPackage.version = version;
      }
      const pins = rootPackage.optionalDependencies;
      if (pins && typeof pins === "object") {
        for (const name of platformNames) {
          if (!(name in pins)) continue; // the root manifest is the authority; reported above
          if (pins[name] === version) continue;
          record(
            lockPath,
            `packages[""].optionalDependencies.${name} is ${pins[name]}, expected ${version}`,
          );
          pins[name] = version;
        }
      }
    }

    for (const [key, entry] of Object.entries(data.packages ?? {})) {
      if (!key.startsWith("node_modules/")) continue;
      const name = key.slice("node_modules/".length);
      if (!platformNames.has(name)) continue;
      if (entry.version !== version) {
        record(lockPath, `${key}.version is ${entry.version}, expected ${version}`);
        entry.version = version;
      }
      if (typeof entry.resolved === "string") {
        const resolved = repinResolved(entry.resolved, name, version);
        if (resolved !== entry.resolved) {
          record(lockPath, `${key}.resolved is ${entry.resolved}, expected ${resolved}`);
          entry.resolved = resolved;
        }
      }
    }

    const next = serializeLike(lock.text, data);
    if (next !== lock.text && !check) {
      writeFileSync(lockPath, next);
      written.add(rel(lockPath));
    }
  }
}

// ---------------------------------------------------------------------------
// 7. Tauri config, only once the desktop manifest exists.
// ---------------------------------------------------------------------------

const tauriPath = path.join(ROOT, "apps/desktop/src-tauri/tauri.conf.json");
if (exists(tauriPath)) {
  const tauri = readJson(tauriPath);
  if (tauri) {
    const current = tauri.data.version;
    const next = setTopLevelString(tauri.text, "version", version);
    if (next === null) {
      problems.push("apps/desktop/src-tauri/tauri.conf.json: no top-level version property");
    } else {
      commit(tauriPath, next, `version is ${current}, expected ${version}`);
    }
  }
}

// ---------------------------------------------------------------------------
// Report.
// ---------------------------------------------------------------------------

if (problems.length) {
  console.error(problems.join("\n"));
  console.error(`sync-version: ${problems.length} structural problem(s)`);
  process.exit(1);
}

if (check) {
  if (drift.length) {
    console.error(drift.join("\n"));
    console.error(`sync-version: ${drift.length} file(s) out of sync with ${version}`);
    process.exit(1);
  }
  console.log(`sync-version: all manifests report ${version}`);
} else if (drift.length) {
  console.log(drift.join("\n"));
  console.log(`sync-version: wrote ${version} to ${written.size} file(s)`);
} else {
  console.log(`sync-version: all manifests report ${version}`);
}
