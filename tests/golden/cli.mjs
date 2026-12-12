#!/usr/bin/env node
/**
 * Golden fixture entry point.
 *
 *   node tests/golden/cli.mjs                     # regenerate tests/golden/golden (Node reference)
 *   node tests/golden/cli.mjs --check             # regenerate in a sandbox and diff against the checked-in set
 *   node tests/golden/cli.mjs --list              # list scenarios
 *   node tests/golden/cli.mjs --only repos-shape  # run a subset
 *   node tests/golden/cli.mjs --keep              # keep the sandbox for inspection
 *   node tests/golden/cli.mjs --against rust.json # compare another implementation's observation dump
 *
 * Rust implementation (same scenarios, fixtures, normaliser and observation ids):
 *
 *   node tests/golden/cli.mjs --backend rust --check           # compare Rust with the checked-in set
 *   node tests/golden/cli.mjs --backend rust --dump /tmp/r.json # write the Rust observation dump
 *   node tests/golden/cli.mjs --against /tmp/r.json            # compare that dump
 *
 * `--backend rust` requires `cargo build -p revision-golden -p revision-cli --bins`
 * (`npm run test:golden:rust` does that first). `REVISION_GOLDEN_BIN` and
 * `REVISION_INTERNAL_BIN` override the binary locations.
 *
 * Exit codes: 0 pass, 1 differences, 2 usage error.
 */

import { writeFile } from "node:fs/promises";
import path from "node:path";
import process from "node:process";

import { DEFAULT_GOLDEN_DIR, generateGolden, writeGoldenSet } from "./generate.mjs";
import { SCENARIOS } from "./registry.mjs";
import { compareGoldenSet, formatGoldenSetReport, loadActualSet, loadGoldenSet } from "./compare.mjs";
import { BACKENDS } from "./lib/backend.mjs";
import { stableStringify } from "./lib/normalize.mjs";

const USAGE = `Usage: node tests/golden/cli.mjs [options]

  --out <dir>        golden directory (default: tests/golden/golden)
  --only <a,b>       run only the named scenarios
  --check            generate into a fresh sandbox and compare with --out
  --against <file>   compare a JSON observation dump instead of generating
  --backend <name>   implementation that observes the fixtures: ${BACKENDS.join(" | ")} (default: node)
  --dump <file>      write the generated observations as a dump (use with --backend rust)
  --list             list scenario names and exit
  --keep             keep the temporary sandbox (prints its path)
  --quiet            only print the final verdict
  -h, --help         show this message
`;

function parseArgs(argv) {
  const options = {
    out: DEFAULT_GOLDEN_DIR,
    only: null,
    check: false,
    against: null,
    backend: "node",
    dump: null,
    list: false,
    keep: false,
    quiet: false,
  };
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    switch (arg) {
      case "--out":
        options.out = argv[++index];
        if (!options.out) throw new Error("--out needs a directory");
        break;
      case "--only":
        options.only = (argv[++index] ?? "")
          .split(",")
          .map((name) => name.trim())
          .filter(Boolean);
        if (!options.only.length) throw new Error("--only needs at least one scenario name");
        break;
      case "--against":
        options.against = argv[++index];
        if (!options.against) throw new Error("--against needs a file");
        break;
      case "--backend":
        options.backend = argv[++index];
        if (!options.backend) throw new Error("--backend needs a name");
        if (!BACKENDS.includes(options.backend)) {
          throw new Error(`unknown backend: ${options.backend}; known: ${BACKENDS.join(", ")}`);
        }
        break;
      case "--dump":
        options.dump = argv[++index];
        if (!options.dump) throw new Error("--dump needs a file");
        break;
      case "--check":
        options.check = true;
        break;
      case "--list":
        options.list = true;
        break;
      case "--keep":
        options.keep = true;
        break;
      case "--quiet":
        options.quiet = true;
        break;
      case "-h":
      case "--help":
        process.stdout.write(USAGE);
        process.exit(0);
        break;
      default:
        throw new Error(`unknown argument: ${arg}`);
    }
  }
  return options;
}

/** Serialise a generated run into the dump format `--against` reads. */
export function toDump(generated) {
  return {
    schemaVersion: generated.manifest.schemaVersion,
    backend: generated.backend,
    roots: generated.roots,
    environment: generated.environment,
    scenarios: Object.fromEntries(
      generated.documents.map((document) => [document.scenario, { observations: document.observations }]),
    ),
  };
}

/**
 * Compare a generated run with the checked-in documents.
 * The reference set is never written here — a non-reference backend can only
 * report differences.
 */
async function compareWithGolden(generated, out) {
  const golden = await loadGoldenSet(out);
  if (!golden.size) return null;
  const actual = Object.fromEntries(
    generated.documents.map((document) => [document.scenario, { observations: document.observations }]),
  );
  const subset = new Map([...golden].filter(([name]) => actual[name]));
  return compareGoldenSet({ golden: subset, actual });
}

/** `--backend rust`: dump and/or compare, never overwrite the reference set. */
async function runNonReferenceBackend(generated, options) {
  if (options.dump) {
    await writeFile(options.dump, `${stableStringify(toDump(generated))}\n`);
    if (!options.quiet) process.stdout.write(`\ndump: ${path.resolve(options.dump)}\n`);
  }
  const result = await compareWithGolden(generated, options.out);
  if (!result) {
    process.stderr.write(`no golden documents in ${options.out}; run without --check first\n`);
    return 2;
  }
  process.stdout.write(`\n${formatGoldenSetReport(result)}\n`);
  if (options.keep) process.stdout.write(`sandbox: ${generated.sandbox.base}\n`);
  return result.equal ? 0 : 1;
}

async function main() {
  let options;
  try {
    options = parseArgs(process.argv.slice(2));
  } catch (error) {
    process.stderr.write(`${error.message}\n\n${USAGE}`);
    return 2;
  }

  if (options.list) {
    for (const scenario of SCENARIOS) process.stdout.write(`${scenario.name}\t${scenario.description}\n`);
    return 0;
  }

  // Path 1: compare an externally produced dump (e.g. the Rust harness).
  if (options.against) {
    const golden = await loadGoldenSet(options.out);
    if (!golden.size) {
      process.stderr.write(`no golden documents in ${options.out}; run without --check first\n`);
      return 2;
    }
    const actual = await loadActualSet(options.against);
    const result = compareGoldenSet({ golden, actual: actual.scenarios ?? {}, only: options.only });
    process.stdout.write(`${formatGoldenSetReport(result)}\n`);
    return result.equal ? 0 : 1;
  }

  // Path 2: generate with an implementation and either write, dump or compare.
  const started = Date.now();
  const generated = await generateGolden({
    only: options.only,
    keep: options.keep,
    backend: options.backend,
    onScenario: options.quiet
      ? null
      : (document) => process.stdout.write(`  ${document.scenario}: ${document.observations.length} observations\n`),
  });

  try {
    // A Rust run never rewrites the reference set: it writes a dump and/or
    // compares itself against the checked-in documents.
    if (options.backend !== "node") return await runNonReferenceBackend(generated, options);

    if (options.check) {
      const result = await compareWithGolden(generated, options.out);
      if (!result) {
        process.stderr.write(`no golden documents in ${options.out}; run without --check first\n`);
        return 2;
      }
      process.stdout.write(`\n${formatGoldenSetReport(result)}\n`);
      if (options.keep) process.stdout.write(`sandbox: ${generated.sandbox.base}\n`);
      return result.equal ? 0 : 1;
    }

    await writeGoldenSet(generated, options.out);
    process.stdout.write(
      `\nwrote ${generated.documents.length} scenario file(s), ` +
        `${generated.manifest.totals.observations} observations to ${options.out} ` +
        `in ${((Date.now() - started) / 1000).toFixed(1)}s\n`,
    );
    if (options.keep) process.stdout.write(`sandbox: ${generated.sandbox.base}\n`);
    return 0;
  } finally {
    await generated.cleanup();
  }
}

main().then(
  (code) => process.exit(code),
  (error) => {
    process.stderr.write(`${error?.stack ?? error}\n`);
    process.exit(2);
  },
);
