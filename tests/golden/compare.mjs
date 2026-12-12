/**
 * Golden comparison layer.
 *
 * The Node reference is the source of truth: the checked-in golden documents
 * pin current Node behaviour, and this module compares any other
 * implementation against them without touching the reference data.
 *
 * Scenario shape is compared by observation `id` (not array position) so an
 * implementation may emit observations in any order. The `call` label is a
 * human description of the request; a mismatch there is reported separately
 * and never fails a comparison.
 */

import { readFile, readdir } from "node:fs/promises";
import path from "node:path";

import { compareGolden, createNormalizer, formatDifferences } from "./lib/normalize.mjs";

/**
 * Normalise an externally produced observation set.
 *
 * @param {object} actual   `{scenarios: {name: {observations: [...]}}}`, may also be a single scenario document.
 * @param {string[]} roots  Absolute sandbox directories used by that implementation.
 */
export function normalizeActual(actual, roots = []) {
  const normalizer = createNormalizer({ roots });
  if (Array.isArray(actual?.observations) && typeof actual.scenario === "string") {
    return normalizer.normalize(actual);
  }
  const scenarios = actual?.scenarios ?? {};
  const out = {};
  for (const [name, document] of Object.entries(scenarios)) {
    out[name] = normalizer.normalize({ scenario: name, ...document });
  }
  return { ...actual, scenarios: out };
}

/** Compare one scenario document against the reference. */
export function compareScenarioDocuments(golden, actual, { maxDifferences = 60 } = {}) {
  const goldenObservations = golden.observations ?? [];
  const actualObservations = actual?.observations ?? [];
  const goldenById = new Map(goldenObservations.map((observation) => [observation.id, observation]));
  const actualById = new Map(actualObservations.map((observation) => [observation.id, observation]));

  const missing = [...goldenById.keys()].filter((id) => !actualById.has(id));
  const extra = [...actualById.keys()].filter((id) => !goldenById.has(id));
  const differences = [];
  const callMismatches = [];
  let matched = 0;

  for (const [id, expected] of goldenById) {
    const candidate = actualById.get(id);
    if (!candidate) continue;
    matched += 1;
    if (candidate.call !== undefined && expected.call !== undefined && candidate.call !== expected.call) {
      callMismatches.push({ id, expected: expected.call, actual: candidate.call });
    }
    const result = compareGolden(expected.result, candidate.result, { maxDifferences });
    if (!result.equal) {
      for (const difference of result.differences) differences.push({ id, ...difference });
    }
  }

  const equal = differences.length === 0 && missing.length === 0 && extra.length === 0;
  return {
    scenario: golden.scenario,
    equal,
    total: goldenById.size,
    matched,
    missing,
    extra,
    differences,
    callMismatches,
  };
}

/** Compact report for one scenario. */
export function formatScenarioReport(report, { limit = 40 } = {}) {
  const lines = [];
  const status = report.equal ? "PASS" : "FAIL";
  lines.push(
    `[${status}] ${report.scenario}: ${report.matched}/${report.total} observations matched` +
      (report.differences.length ? `, ${report.differences.length} value difference(s)` : "") +
      (report.missing.length ? `, ${report.missing.length} missing` : "") +
      (report.extra.length ? `, ${report.extra.length} unexpected` : ""),
  );
  if (report.missing.length) lines.push(`  missing ids: ${report.missing.join(", ")}`);
  if (report.extra.length) lines.push(`  unexpected ids: ${report.extra.join(", ")}`);
  if (report.callMismatches.length) {
    lines.push(`  call label differences (informational): ${report.callMismatches.map((item) => item.id).join(", ")}`);
  }
  if (report.differences.length) {
    const grouped = new Map();
    for (const difference of report.differences) {
      if (!grouped.has(difference.id)) grouped.set(difference.id, []);
      grouped.get(difference.id).push(difference);
    }
    for (const [id, entries] of grouped) {
      lines.push(`  ${id}:`);
      lines.push(
        formatDifferences(entries, { limit: Math.max(1, Math.floor(limit / grouped.size)) })
          .split("\n")
          .map((line) => `    ${line}`)
          .join("\n"),
      );
    }
  }
  return lines.join("\n");
}

/** Read every checked-in golden document. */
export async function loadGoldenSet(dir) {
  const documents = new Map();
  let entries;
  try {
    entries = await readdir(dir);
  } catch {
    return documents;
  }
  for (const entry of entries.sort()) {
    if (!entry.endsWith(".json") || entry === "manifest.json") continue;
    const document = JSON.parse(await readFile(path.join(dir, entry), "utf8"));
    documents.set(document.scenario, document);
  }
  return documents;
}

/** Read a dump produced by another implementation. */
export async function loadActualSet(filePath) {
  const raw = JSON.parse(await readFile(filePath, "utf8"));
  return normalizeActual(raw, raw.roots ?? []);
}

/**
 * Compare a whole golden set.
 *
 * @param {object} options
 * @param {Map<string, object>} options.golden      Reference documents by scenario name.
 * @param {Record<string, object>} options.actual   Candidate documents by scenario name.
 * @param {string[]|null} [options.only]
 */
export function compareGoldenSet({ golden, actual, only = null }) {
  const reports = [];
  for (const [name, document] of golden) {
    if (only && !only.includes(name)) continue;
    const candidate = actual[name];
    if (!candidate) {
      reports.push({
        scenario: name,
        equal: false,
        total: document.observations.length,
        matched: 0,
        missing: document.observations.map((observation) => observation.id),
        extra: [],
        differences: [],
        callMismatches: [],
      });
      continue;
    }
    reports.push(compareScenarioDocuments(document, candidate));
  }
  return { equal: reports.every((report) => report.equal), reports };
}

export function formatGoldenSetReport({ equal, reports }) {
  const lines = reports.map((report) => formatScenarioReport(report));
  const totals = reports.reduce(
    (accumulator, report) => ({
      matched: accumulator.matched + report.matched,
      total: accumulator.total + report.total,
      differences: accumulator.differences + report.differences.length,
    }),
    { matched: 0, total: 0, differences: 0 },
  );
  lines.push(
    `\n${equal ? "PASS" : "FAIL"}: ${totals.matched}/${totals.total} observations matched, ${totals.differences} value difference(s)`,
  );
  return lines.join("\n");
}
