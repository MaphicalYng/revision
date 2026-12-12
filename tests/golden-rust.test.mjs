import test from "node:test";
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { createRustBackend } from "./golden/lib/backend.mjs";
import { compareScenarioDocuments } from "./golden/compare.mjs";
import { readGoldenDocument } from "./golden/generate.mjs";

/**
 * Tests for the golden Rust adapter itself.
 *
 * They pin three properties the comparison depends on:
 *
 * 1. **Determinism / isolation** — the same call set produces the same dump,
 *    and one failing call never poisons the others.
 * 2. **No re-implementation** — observations come from the native binaries, so
 *    a missing binary fails loudly instead of silently falling back to Node.
 * 3. **Honest errors** — the adapter reports the native `CoreError` (name, code,
 *    message) instead of translating it into the Node reference's wording.
 *
 * The fixture-level parity with the checked-in golden is covered by
 * `npm run test:golden:rust`; these tests stay cheap and do not build fixtures.
 */

const ROOT = path.resolve(fileURLToPath(new URL("..", import.meta.url)));
const DEBUG_DIR = path.join(ROOT, "target", "debug");
const GOLDEN_BIN = process.env.REVISION_GOLDEN_BIN ?? path.join(DEBUG_DIR, "revision-golden");
const INTERNAL_BIN = process.env.REVISION_INTERNAL_BIN ?? path.join(DEBUG_DIR, "revision-internal");

function ensureBinaries() {
  if (existsSync(GOLDEN_BIN) && existsSync(INTERNAL_BIN)) return;
  execFileSync("cargo", ["build", "-p", "revision-golden", "-p", "revision-cli", "--bins"], {
    cwd: ROOT,
    stdio: "inherit",
  });
}

function backend() {
  ensureBinaries();
  return createRustBackend({ goldenBin: GOLDEN_BIN, internalBin: INTERNAL_BIN });
}

function createRepo() {
  const sandbox = mkdtempSync(path.join(tmpdir(), "revision-golden-rust-"));
  const repo = path.join(sandbox, "repo");
  const env = { ...process.env, GIT_CONFIG_NOSYSTEM: "1", GIT_CONFIG_GLOBAL: "/dev/null" };
  const git = (args) => execFileSync("git", args, { cwd: repo, encoding: "utf8", env });
  execFileSync("git", ["init", "-q", "--initial-branch=main", repo], { env });
  git(["config", "user.name", "Golden Adapter"]);
  git(["config", "user.email", "adapter@example.com"]);
  writeFileSync(path.join(repo, "a.txt"), "one\n");
  git(["add", "a.txt"]);
  git(["commit", "-qm", "first"]);
  return { sandbox, repo };
}

test("rust adapter: the same call set produces an identical result list", async () => {
  const rust = backend();
  const calls = [
    { kind: "parseGitDiff", raw: "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-a\n+b\n" },
    { kind: "wordSpans", a: "const value = 1;", b: "const value = 2;" },
    { kind: "countChanges", raw: "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-a\n+b\n" },
  ];
  const first = await rust.runBatch(calls);
  const second = await rust.runBatch(calls);
  assert.deepEqual(second, first);
  assert.equal(first.length, 3);
  for (const entry of first) assert.ok("value" in entry, `expected a value, got ${JSON.stringify(entry)}`);
});

test("rust adapter: one failing call does not poison the rest of the batch", async () => {
  const rust = backend();
  const results = await rust.runBatch([
    { kind: "parseGitDiff", raw: "" },
    { kind: "startServer", path: path.join(tmpdir(), "revision-golden-absent-root") },
    { kind: "wordSpans", a: "same", b: "same" },
  ]);
  assert.deepEqual(results[0], { value: [] });
  assert.ok(results[1].error, "the missing root must be reported as an error");
  assert.deepEqual(results[2], { value: null });
});

test("rust adapter: listRepos reports the reference's scandir failure", async () => {
  const rust = backend();
  const missing = path.join(tmpdir(), "revision-golden-absent-root");

  await assert.rejects(
    () => rust.listRepos(missing),
    (error) => {
      // `listRepos` scans, so the failure is the scan's: bare `Error` (an `fs`
      // exception has no custom class), the errno as `code`, and the message
      // naming the operation and the path the reference uses too.
      assert.equal(error.name, "Error");
      assert.equal(error.code, "ENOENT");
      assert.equal(
        error.message,
        `ENOENT: no such file or directory, scandir '${missing}'`,
      );
      return true;
    },
  );
});

test("rust adapter: startServer validation reports the stat failure", async () => {
  const rust = backend();
  const missing = path.join(tmpdir(), "revision-golden-absent-root");

  await assert.rejects(
    () => rust.startServerValidation(missing),
    (error) => {
      // Serving stats its root first, so the operation in the message is
      // `stat`, not `scandir`.
      assert.equal(error.name, "Error");
      assert.equal(error.code, "ENOENT");
      assert.equal(
        error.message,
        `ENOENT: no such file or directory, stat '${missing}'`,
      );
      return true;
    },
  );
});

test("rust adapter: a missing binary fails loudly instead of falling back to Node", async () => {
  const rust = createRustBackend({
    goldenBin: path.join(tmpdir(), "revision-golden-does-not-exist"),
    internalBin: INTERNAL_BIN,
  });
  await assert.rejects(() => rust.parseGitDiff(""), /cannot run|ENOENT/);
});

test("rust adapter: diff-parser observations match the checked-in golden", async () => {
  const rust = backend();
  const raw = "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1,3 +1,3 @@\n line one\n-old line\n+new line\n line three\n";
  const golden = await readGoldenDocument("diff-parser");
  const byId = new Map(golden.observations.map((observation) => [observation.id, observation]));
  const actual = {
    observations: [
      { id: "parser:simple", call: "parseGitDiff(<simple>)", result: await rust.parseGitDiff(raw) },
      { id: "parser:rows-simple", call: "toSideBySide(<simple>.hunks)", result: await rust.toSideBySide(raw) },
      { id: "parser:counts-simple", call: "countChanges(<simple>.hunks)", result: await rust.countChanges(raw) },
    ],
  };
  const report = compareScenarioDocuments(
    { scenario: "diff-parser", observations: actual.observations.map((o) => byId.get(o.id)) },
    actual,
  );
  assert.deepEqual(report.differences, []);
  assert.deepEqual(report.missing, []);
  assert.deepEqual(report.extra, []);
});

test("rust adapter: HTTP observations use the real server and its bearer token", async () => {
  const { sandbox, repo } = createRepo();
  const rust = backend();
  let server;
  try {
    server = await rust.startServer(repo);
    assert.match(server.url, /^http:\/\/127\.0\.0\.1:\d+$/);
    assert.ok(server.headers.authorization?.startsWith("Bearer "), "the handshake token must be used");

    const anonymous = await fetch(`${server.url}/api/health`);
    assert.equal(anonymous.status, 401, "the native server must reject an unauthenticated request");
    assert.equal(anonymous.headers.get("www-authenticate"), "Bearer");

    const authorized = await fetch(`${server.url}/api/health`, { headers: server.headers });
    assert.equal(authorized.status, 200);
    assert.deepEqual(await authorized.json(), { ok: true });

    const repos = await fetch(`${server.url}/api/repos`, { headers: server.headers });
    const body = await repos.json();
    assert.equal(body.repos.length, 1);
    assert.equal(body.repos[0].id, "repo");
  } finally {
    if (server) await server.close();
    rmSync(sandbox, { recursive: true, force: true });
  }
});

test("rust adapter: closing the server releases the process and the port", async () => {
  const { sandbox, repo } = createRepo();
  const rust = backend();
  try {
    const server = await rust.startServer(repo);
    await server.close();
    await assert.rejects(() => fetch(`${server.url}/api/health`), /fetch failed|ECONNREFUSED/);
  } finally {
    rmSync(sandbox, { recursive: true, force: true });
  }
});

test("golden cli: an unknown backend is a usage error and writes nothing", async () => {
  const { spawnSync } = await import("node:child_process");
  const result = spawnSync(process.execPath, [path.join(ROOT, "tests", "golden", "cli.mjs"), "--backend", "cobol"], {
    cwd: ROOT,
    encoding: "utf8",
  });
  assert.equal(result.status, 2);
  assert.match(result.stderr, /unknown backend: cobol/);
});

test("golden cli: --backend rust never rewrites the checked-in golden", async () => {
  const goldenDir = path.join(ROOT, "tests", "golden", "golden");
  const snapshot = () =>
    Object.fromEntries(
      readdirSync(goldenDir)
        .sort()
        .map((name) => [name, readFileSync(path.join(goldenDir, name), "utf8")]),
    );
  const before = snapshot();

  const { spawnSync } = await import("node:child_process");
  const result = spawnSync(
    process.execPath,
    [path.join(ROOT, "tests", "golden", "cli.mjs"), "--backend", "rust", "--only", "diff-parser", "--quiet"],
    { cwd: ROOT, encoding: "utf8", env: { ...process.env, REVISION_GOLDEN_BIN: GOLDEN_BIN } },
  );
  // A subset run shifts the deterministic commit clock, so the comparison is
  // allowed to report differences; what matters is that nothing was written.
  assert.equal(result.status, 0, `expected the pure parser subset to pass:\n${result.stdout}\n${result.stderr}`);

  const after = snapshot();
  assert.deepEqual(after, before, "the reference golden set must not be modified by a Rust run");
});
