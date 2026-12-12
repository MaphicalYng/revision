/**
 * Golden fixture registry. Order here defines generation order and the order of
 * the entries in `manifest.json`; observation ids are matched by id, not by
 * position, so a Rust implementation never depends on this list.
 */

import { repoScenarios } from "./scenarios/repos.mjs";
import { historyScenarios } from "./scenarios/history.mjs";
import { diffScenarios } from "./scenarios/diffs.mjs";
import { worktreeScenarios } from "./scenarios/worktree.mjs";
import { transitionScenarios } from "./scenarios/transitions.mjs";

export const SCHEMA_VERSION = 1;

export const SCENARIOS = [
  ...repoScenarios,
  ...historyScenarios,
  ...diffScenarios,
  ...worktreeScenarios,
  ...transitionScenarios,
];

export const SCENARIO_NAMES = SCENARIOS.map((scenario) => scenario.name);

export function selectScenarios(only) {
  if (!only) return SCENARIOS;
  const wanted = new Set(only);
  const unknown = [...wanted].filter((name) => !SCENARIO_NAMES.includes(name));
  if (unknown.length) {
    throw new Error(`unknown scenario(s): ${unknown.join(", ")}; known: ${SCENARIO_NAMES.join(", ")}`);
  }
  return SCENARIOS.filter((scenario) => wanted.has(scenario.name));
}
