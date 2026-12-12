/**
 * Normalisation and comparison for the golden fixtures.
 *
 * Golden data must be byte-identical on every run and on every machine, so
 * every absolute path produced by the fixtures is replaced by a stable token
 * and object keys are sorted. Nothing else is rewritten: commit SHAs, dates,
 * byte counts and diff text are contract data and must be compared verbatim.
 *
 * A difference report always keeps the raw expected/actual values so a Rust
 * mismatch can be diagnosed without regenerating the fixture.
 */

import os from "node:os";
import { realpath } from "node:fs/promises";
import path from "node:path";

/** Stable placeholders. Keep in sync with tests/golden/README.md. */
export const TOKENS = Object.freeze({
  root: "<ROOT>",
  tmp: "<TMP>",
  project: "<PROJECT>",
});

/**
 * Build a normalizer. Prefixes are replaced longest-first so a nested
 * directory never leaves a partially substituted path behind.
 *
 * @param {object} options
 * @param {string[]} options.roots  Sandbox directories, replaced by <ROOT>.
 * @param {string[]} [options.projects] Project directories, replaced by <PROJECT>.
 */
export function createNormalizer({ roots = [], projects = [] } = {}) {
  const rules = [];
  for (const root of roots) {
    if (!root) continue;
    rules.push([root, TOKENS.root]);
    rules.push([path.sep === "/" ? root.replace(/^\/private/, "") : root, TOKENS.root]);
  }
  for (const project of projects) {
    if (!project) continue;
    rules.push([project, TOKENS.project]);
  }
  const temporary = os.tmpdir();
  rules.push([temporary, TOKENS.tmp]);
  rules.push([path.sep === "/" ? temporary.replace(/^\/private/, "") : temporary, TOKENS.tmp]);

  // Deduplicate and sort by length so `<ROOT>/x` never becomes `<TMP>/...`.
  const ordered = [...new Map(rules.filter(([needle]) => needle.length > 1)).entries()].sort(
    ([a], [b]) => b.length - a.length,
  );

  const normalizeString = (input) => {
    let value = input;
    for (const [needle, token] of ordered) {
      if (value.includes(needle)) value = value.split(needle).join(token);
    }
    return value;
  };

  const normalize = (value) => {
    if (typeof value === "string") return normalizeString(value);
    if (Array.isArray(value)) return value.map(normalize);
    if (value && typeof value === "object") {
      const out = {};
      for (const key of Object.keys(value)) out[normalizeString(key)] = normalize(value[key]);
      return out;
    }
    return value;
  };

  return { normalize, normalizeString };
}

/** Register the sandbox (and its realpath) as `<ROOT>`. */
export async function sandboxNormalizer(ctx, { projects = [] } = {}) {
  const roots = new Set([ctx.base]);
  try {
    roots.add(await realpath(ctx.base));
  } catch {
    /* already gone */
  }
  return createNormalizer({ roots: [...roots], projects });
}

/** Recursively sort object keys so serialization is stable across runtimes. */
export function sortValue(value) {
  if (Array.isArray(value)) return value.map(sortValue);
  if (value && typeof value === "object") {
    const out = {};
    // `undefined` members do not survive a JSON round-trip, so drop them here:
    // an in-memory document and its file must compare equal.
    for (const key of Object.keys(value).sort()) {
      if (value[key] === undefined) continue;
      out[key] = sortValue(value[key]);
    }
    return out;
  }
  return value;
}

export function stableStringify(value, space = 2) {
  return JSON.stringify(sortValue(value), null, space);
}

/** Deep equality that treats object key order as irrelevant. */
export function deepEqual(a, b) {
  if (a === b) return true;
  if (typeof a !== typeof b) return false;
  if (a === null || b === null) return false;
  if (typeof a !== "object") return Number.isNaN(a) && Number.isNaN(b);
  if (Array.isArray(a) !== Array.isArray(b)) return false;
  if (Array.isArray(a)) {
    if (a.length !== b.length) return false;
    return a.every((item, index) => deepEqual(item, b[index]));
  }
  const aKeys = Object.keys(a).filter((key) => a[key] !== undefined).sort();
  const bKeys = Object.keys(b).filter((key) => b[key] !== undefined).sort();
  if (aKeys.length !== bKeys.length || aKeys.some((key, index) => key !== bKeys[index])) return false;
  return aKeys.every((key) => deepEqual(a[key], b[key]));
}

/**
 * Compare two golden documents and list every structural difference.
 *
 * @returns {{equal: boolean, differences: Array<{path: string, kind: string, expected?: unknown, actual?: unknown}>}}
 */
export function compareGolden(rawExpected, rawActual, { maxDifferences = 200 } = {}) {
  // Canonicalise first: key order is irrelevant and `undefined` members do not
  // survive serialisation, so they must not count as a difference either.
  const expected = sortValue(rawExpected);
  const actual = sortValue(rawActual);
  const differences = [];

  const push = (pointer, kind, expectedValue, actualValue) => {
    if (differences.length >= maxDifferences) return;
    const entry = { path: pointer, kind };
    if (kind !== "missing_actual" && kind !== "type_mismatch") entry.expected = expectedValue;
    if (kind !== "missing_expected") entry.actual = actualValue;
    if (kind === "type_mismatch") {
      entry.expected = expectedValue;
      entry.actual = actualValue;
    }
    differences.push(entry);
  };

  const walk = (left, right, pointer) => {
    if (differences.length >= maxDifferences) return;
    const leftIsArray = Array.isArray(left);
    const rightIsArray = Array.isArray(right);
    if (leftIsArray || rightIsArray) {
      if (!leftIsArray || !rightIsArray) {
        push(pointer || "/", "type_mismatch", Array.isArray(left) ? "array" : typeof left, Array.isArray(right) ? "array" : typeof right);
        return;
      }
      const max = Math.max(left.length, right.length);
      for (let i = 0; i < max; i += 1) {
        if (i >= left.length) push(`${pointer}/${i}`, "missing_expected", undefined, right[i]);
        else if (i >= right.length) push(`${pointer}/${i}`, "missing_actual", left[i], undefined);
        else walk(left[i], right[i], `${pointer}/${i}`);
      }
      return;
    }

    const leftIsObject = left !== null && typeof left === "object";
    const rightIsObject = right !== null && typeof right === "object";
    if (leftIsObject || rightIsObject) {
      if (!leftIsObject || !rightIsObject) {
        push(pointer || "/", "type_mismatch", left === null ? "null" : typeof left, right === null ? "null" : typeof right);
        return;
      }
      const keys = [...new Set([...Object.keys(left), ...Object.keys(right)])].sort();
      for (const key of keys) {
        const nextPointer = `${pointer}/${key}`;
        if (!(key in left)) push(nextPointer, "missing_expected", undefined, right[key]);
        else if (!(key in right)) push(nextPointer, "missing_actual", left[key], undefined);
        else walk(left[key], right[key], nextPointer);
      }
      return;
    }

    if (!Object.is(left, right)) push(pointer || "/", "value_mismatch", left, right);
  };

  walk(expected, actual, "");
  return { equal: differences.length === 0, differences };
}

/** Compact human-readable difference list for CLI output. */
export function formatDifferences(differences, { limit = 40 } = {}) {
  const shown = differences.slice(0, limit).map((difference) => {
    const location = difference.path || "/";
    switch (difference.kind) {
      case "missing_actual":
        return `${location}  missing in actual (expected ${preview(difference.expected)})`;
      case "missing_expected":
        return `${location}  unexpected in actual (actual ${preview(difference.actual)})`;
      case "type_mismatch":
        return `${location}  type mismatch: expected ${preview(difference.expected)} actual ${preview(difference.actual)}`;
      default:
        return `${location}\n    expected: ${preview(difference.expected)}\n    actual:   ${preview(difference.actual)}`;
    }
  });
  if (differences.length > shown.length) shown.push(`… ${differences.length - shown.length} more difference(s)`);
  return shown.join("\n");
}

function preview(value, maxLength = 220) {
  if (value === undefined) return "<absent>";
  const text = typeof value === "string" ? JSON.stringify(value) : JSON.stringify(value);
  if (text === undefined) return String(value);
  return text.length > maxLength ? `${text.slice(0, maxLength)}…` : text;
}
