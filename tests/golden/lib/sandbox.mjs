/**
 * Isolated, deterministic Git sandbox for the golden fixtures.
 *
 * Every fixture lives under one freshly created temporary directory. Git is
 * pinned to that directory so it can never discover a repository above it,
 * and the user's global/system config is neutralised so branch naming,
 * signing, autocrlf, diff drivers and hooks cannot leak into the golden data.
 *
 * Determinism comes from fixed identities, fixed timezone and a monotonic
 * per-commit timestamp counter: identical fixture code produces identical
 * object IDs on the same git version.
 */

import { chmod, mkdtemp, mkdir, readdir, readFile, realpath, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";

/** Fixed epoch for every fixture commit; ISO form is 2023-11-14T22:13:20Z. */
export const FIXTURE_EPOCH = 1_700_000_000;

/** Seconds between consecutive fixture commits. */
const TICK_SECONDS = 60;

export const FIXTURE_IDENTITY = Object.freeze({
  authorName: "Golden Author",
  authorEmail: "author@example.com",
  committerName: "Golden Committer",
  committerEmail: "committer@example.com",
});

/**
 * Keys this module owns in `process.env`. The code under test spawns git with
 * `{...process.env}`, so these must be set on the test process itself, not just
 * on our own git calls.
 */
const OWNED_ENV = [
  "GIT_CONFIG_GLOBAL",
  "GIT_CONFIG_SYSTEM",
  "GIT_CONFIG_NOSYSTEM",
  "GIT_CEILING_DIRECTORIES",
  "GIT_TERMINAL_PROMPT",
  "GIT_AUTHOR_NAME",
  "GIT_AUTHOR_EMAIL",
  "GIT_AUTHOR_DATE",
  "GIT_COMMITTER_NAME",
  "GIT_COMMITTER_EMAIL",
  "GIT_COMMITTER_DATE",
  "TZ",
  "LC_ALL",
  "LANG",
];

/** Variables that would redirect git at a repository we do not own. */
const HOSTILE_ENV = ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_OBJECT_DIRECTORY", "GIT_CONFIG"];

/** `@<unix> +0000` is git's own raw date syntax and is timezone-independent. */
/**
 * Delete the sandbox even when a fixture left a `chmod 000` directory behind
 * (the root-failure scenario deliberately creates one).
 */
async function removeTree(dir) {
  await restoreModes(dir);
  await rm(dir, { recursive: true, force: true });
}

async function restoreModes(dir) {
  let entries;
  try {
    entries = await readdir(dir, { withFileTypes: true });
  } catch {
    return;
  }
  await chmod(dir, 0o755).catch(() => {});
  for (const entry of entries) {
    if (!entry.isDirectory()) continue;
    await restoreModes(`${dir}/${entry.name}`);
  }
}

export function gitDate(offsetSeconds) {
  return `@${FIXTURE_EPOCH + offsetSeconds} +0000`;
}

/**
 * Create the sandbox and install its git environment on `process.env`.
 * Returns a context object used by every fixture module.
 */
export async function createSandbox({ keep = false, prefix = "revision-golden-" } = {}) {
  const base = await realpath(await mkdtemp(path.join(os.tmpdir(), prefix)));
  const emptyConfig = path.join(base, "empty-gitconfig");
  await writeFile(emptyConfig, "");

  const previous = new Map();
  for (const key of [...OWNED_ENV, ...HOSTILE_ENV]) previous.set(key, process.env[key]);
  for (const key of HOSTILE_ENV) delete process.env[key];

  const env = {
    GIT_CONFIG_GLOBAL: emptyConfig,
    GIT_CONFIG_SYSTEM: emptyConfig,
    GIT_CONFIG_NOSYSTEM: "1",
    GIT_CEILING_DIRECTORIES: base,
    GIT_TERMINAL_PROMPT: "0",
    GIT_AUTHOR_NAME: FIXTURE_IDENTITY.authorName,
    GIT_AUTHOR_EMAIL: FIXTURE_IDENTITY.authorEmail,
    GIT_COMMITTER_NAME: FIXTURE_IDENTITY.committerName,
    GIT_COMMITTER_EMAIL: FIXTURE_IDENTITY.committerEmail,
    GIT_AUTHOR_DATE: gitDate(0),
    GIT_COMMITTER_DATE: gitDate(0),
    TZ: "UTC",
    LC_ALL: "C",
    LANG: "C",
  };
  Object.assign(process.env, env);

  let tick = 0;
  let closed = false;

  const ctx = {
    base,
    epoch: FIXTURE_EPOCH,
    identity: FIXTURE_IDENTITY,
    /** Monotonic commit timestamp, deliberately separate from wall clock. */
    nextDate() {
      tick += 1;
      return gitDate(tick * TICK_SECONDS);
    },
    /** Absolute path inside the sandbox; refuses to escape it. */
    path(...parts) {
      const full = path.resolve(base, ...parts);
      if (full !== base && !full.startsWith(base + path.sep)) {
        throw new Error(`sandbox escape: ${full}`);
      }
      return full;
    },
    async mkdir(...parts) {
      const full = ctx.path(...parts);
      await mkdir(full, { recursive: true });
      return full;
    },
    async write(...parts) {
      const content = parts.pop();
      const full = ctx.path(...parts);
      await mkdir(path.dirname(full), { recursive: true });
      await writeFile(full, content);
      return full;
    },
    async read(...parts) {
      return readFile(ctx.path(...parts), "utf8");
    },
    /** True when `candidate` is inside the sandbox. */
    contains(candidate) {
      const full = path.resolve(candidate);
      return full === base || full.startsWith(base + path.sep);
    },
    get gitEnv() {
      return { ...env };
    },
    async cleanup() {
      if (closed) return;
      closed = true;
      for (const [key, value] of previous) {
        if (value === undefined) delete process.env[key];
        else process.env[key] = value;
      }
      if (!keep) await removeTree(base);
    },
  };

  return ctx;
}
