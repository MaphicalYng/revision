/**
 * Golden fixture generator.
 *
 * One run creates a single temporary sandbox, prepares every selected scenario
 * inside it, and records normalised observations. Nothing outside the sandbox is
 * written and `process.env` is restored afterwards, so the generator can run
 * inside `node --test` next to the other suites.
 */

import { execFile } from "node:child_process";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import path from "node:path";
import { promisify } from "node:util";

import { SCHEMA_VERSION, SCENARIOS, selectScenarios } from "./registry.mjs";
import { createSandbox } from "./lib/sandbox.mjs";
import { sandboxNormalizer, sortValue, stableStringify } from "./lib/normalize.mjs";
import { startFixtureServer } from "./lib/observe.mjs";
import { createBackend } from "./lib/backend.mjs";

const run = promisify(execFile);

/** Repository root of this project (used for the informational reference commit). */
export const PROJECT_ROOT = path.resolve(import.meta.dirname, "../..");

/** Directory that holds the checked-in golden documents. */
export const DEFAULT_GOLDEN_DIR = path.join(import.meta.dirname, "golden");

async function gitVersion() {
  try {
    const { stdout } = await run("git", ["--version"]);
    return stdout.trim();
  } catch {
    return "git not available";
  }
}

async function referenceCommit() {
  try {
    const { stdout } = await run("git", ["-C", PROJECT_ROOT, "rev-parse", "HEAD"]);
    return stdout.trim();
  } catch {
    return null;
  }
}

/**
 * Generate the golden documents.
 *
 * @param {object} [options]
 * @param {string[]|null} [options.only]  Scenario names to run (default: all).
 * @param {boolean} [options.keep]        Keep the sandbox for inspection.
 * @param {(document: object) => void} [options.onScenario]
 * @returns {Promise<{documents: object[], manifest: object, sandbox: object, cleanup: () => Promise<void>}>}
 */
/**
 * Generate the golden documents.
 *
 * Fixtures are always built by the JavaScript sandbox (they only need `git`);
 * `backend` decides which implementation observes them. With the default
 * `node` backend the output is the reference set; with `rust` it is a comparable
 * observation dump.
 *
 * @param {object} [options]
 * @param {string[]|null} [options.only]  Scenario names to run (default: all).
 * @param {boolean} [options.keep]        Keep the sandbox for inspection.
 * @param {string} [options.backend]      `node` (reference) or `rust`.
 * @param {object} [options.backendOptions] Binary overrides for the Rust backend.
 * @param {(document: object) => void} [options.onScenario]
 * @returns {Promise<{documents: object[], manifest: object, sandbox: object, cleanup: () => Promise<void>}>}
 */
export async function generateGolden({
  only = null,
  keep = false,
  backend = "node",
  backendOptions = {},
  onScenario = null,
} = {}) {
  const scenarios = selectScenarios(only);
  const implementation = await createBackend(backend, backendOptions);
  const ctx = await createSandbox({ keep });
  const normalizer = await sandboxNormalizer(ctx, { projects: [PROJECT_ROOT] });
  const environment = {
    backend: implementation.name,
    node: process.version,
    git: await gitVersion(),
    platform: process.platform,
    arch: process.arch,
  };
  const documents = [];

  try {
    for (const scenario of scenarios) {
      const fixture = scenario.prepare ? await scenario.prepare(ctx) : { root: null, fixtures: {} };
      // Observations see one flat view: `root` plus every fixture fact.
      const view = { root: fixture.root ?? null, ...(fixture.fixtures ?? {}) };
      let server = null;
      let observations;
      try {
        if (scenario.server) {
          if (!fixture.root) throw new Error(`scenario ${scenario.name} needs a root directory`);
          server = await startFixtureServer(implementation, fixture.root);
        }
        observations = await scenario.observe(ctx, view, server, implementation);
      } finally {
        if (server) await server.close();
      }

      const document = {
        schemaVersion: SCHEMA_VERSION,
        scenario: scenario.name,
        description: scenario.description,
        // `sortValue` also drops undefined members, so the in-memory document is
        // exactly what the JSON round-trip produces (the comparator relies on it).
        fixtures: sortValue(normalizer.normalize(fixture.fixtures ?? {})),
        observations: sortValue(normalizer.normalize(observations)),
      };
      documents.push(document);
      if (onScenario) onScenario(document);
    }
  } catch (error) {
    await ctx.cleanup();
    throw error;
  }

  const manifest = {
    schemaVersion: SCHEMA_VERSION,
    generator: "tests/golden/cli.mjs",
    backend: implementation.name,
    referenceCommit: await referenceCommit(),
    environment,
    scenarios: documents.map((document) => ({
      name: document.scenario,
      description: document.description,
      observations: document.observations.length,
      file: `${document.scenario}.json`,
    })),
    totals: {
      scenarios: documents.length,
      observations: documents.reduce((sum, document) => sum + document.observations.length, 0),
    },
  };

  return {
    documents,
    manifest,
    sandbox: ctx,
    environment,
    backend: implementation.name,
    /** Absolute sandbox directories, for `loadActualSet` normalisation. */
    roots: [ctx.base, await realpathSafe(ctx.base)].filter(Boolean),
    async cleanup() {
      await ctx.cleanup();
    },
  };
}

async function realpathSafe(dir) {
  try {
    const { realpath } = await import("node:fs/promises");
    return await realpath(dir);
  } catch {
    return null;
  }
}

/** Write one document per scenario plus the manifest. */
export async function writeGoldenSet({ documents, manifest }, outDir = DEFAULT_GOLDEN_DIR) {
  await mkdir(outDir, { recursive: true });
  for (const document of documents) {
    await writeFile(path.join(outDir, `${document.scenario}.json`), `${stableStringify(document)}\n`);
  }
  await writeFile(path.join(outDir, "manifest.json"), `${stableStringify(manifest)}\n`);
  return outDir;
}

/** Read a single golden document from disk. */
export async function readGoldenDocument(scenario, outDir = DEFAULT_GOLDEN_DIR) {
  return JSON.parse(await readFile(path.join(outDir, `${scenario}.json`), "utf8"));
}

/** Read the manifest, or null when the golden set has not been generated yet. */
export async function readGoldenManifest(outDir = DEFAULT_GOLDEN_DIR) {
  try {
    return JSON.parse(await readFile(path.join(outDir, "manifest.json"), "utf8"));
  } catch {
    return null;
  }
}

export { SCENARIOS, SCHEMA_VERSION };
