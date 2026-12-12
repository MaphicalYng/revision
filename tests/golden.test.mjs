/**
 * Contract-baseline tests for the golden fixture generator.
 *
 * These tests assert properties of the generator and of the checked-in
 * reference data — they never assert on Rust code. The Rust core is compared
 * separately with `node tests/golden/cli.mjs --against <dump.json>`.
 */

import assert from "node:assert/strict";
import { readdir, stat } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import test, { after } from "node:test";

import { compareGoldenSet, loadGoldenSet } from "./golden/compare.mjs";
import { DEFAULT_GOLDEN_DIR, generateGolden } from "./golden/generate.mjs";
import { stableStringify } from "./golden/lib/normalize.mjs";
import { createSandbox } from "./golden/lib/sandbox.mjs";

/** One full generation, shared by every structural assertion below. */
let fullRun = null;
function fullGeneration() {
  fullRun ??= generateGolden({});
  return fullRun;
}

// Every sandbox is a real temp directory: drop the shared one when the file ends.
after(async () => {
  if (fullRun) await (await fullRun).cleanup();
});

function byScenario(documents) {
  return new Map(documents.map((document) => [document.scenario, document]));
}

function observationsOf(document) {
  return new Map(document.observations.map((observation) => [observation.id, observation]));
}

function resultOf(document, id) {
  const observation = observationsOf(document).get(id);
  assert.ok(observation, `missing observation ${id} in ${document.scenario}`);
  return observation.result;
}

test("golden generation is byte-for-byte deterministic", async () => {
  const only = ["repos-shape", "unborn"];
  const first = await generateGolden({ only });
  const second = await generateGolden({ only });
  // Keep the sandboxes only until both runs are compared, then remove them.
  try {

    assert.equal(
      stableStringify(first.documents),
      stableStringify(second.documents),
      "two runs over the same fixtures produced different output",
    );

    // Object ids are content + timestamp derived, so they must repeat as well.
    const firstShas = first.documents.flatMap((document) =>
      (stableStringify(document).match(/\b[0-9a-f]{40}\b/g) ?? []).sort(),
    );
    const secondShas = second.documents.flatMap((document) =>
      (stableStringify(document).match(/\b[0-9a-f]{40}\b/g) ?? []).sort(),
    );
    assert.deepEqual(firstShas, secondShas);
    assert.ok(firstShas.length > 0, "fixtures should contain commit ids");
  } finally {
    await first.cleanup();
    await second.cleanup();
  }
});

test("sandbox is isolated, pinned and removed on cleanup", async () => {
  const sandbox = await createSandbox({});
  try {
    assert.match(sandbox.base, /revision-golden-/, "sandbox must live in a dedicated temp directory");
    assert.equal(await stat(sandbox.base).then((info) => info.isDirectory()), true);
    assert.equal(path.resolve(os.tmpdir()).endsWith(path.basename(path.dirname(sandbox.base))), true);

    // Git must never walk above the sandbox, and user/system config must not apply.
    assert.equal(sandbox.gitEnv.GIT_CEILING_DIRECTORIES, sandbox.base);
    assert.equal(sandbox.gitEnv.GIT_CONFIG_NOSYSTEM, "1");
    assert.equal(sandbox.gitEnv.TZ, "UTC");

    // Path helper refuses to escape.
    assert.throws(() => sandbox.path("..", "escape"), /sandbox escape/);
    assert.equal(sandbox.contains(sandbox.path("a", "b")), true);
    assert.equal(sandbox.contains("/etc/passwd"), false);

    // Timestamps are a fixed counter, not the clock.
    assert.equal(sandbox.nextDate(), "@1700000060 +0000");
    assert.equal(sandbox.nextDate(), "@1700000120 +0000");
  } finally {
    const base = sandbox.base;
    await sandbox.cleanup();
    await assert.rejects(stat(base), /ENOENT/, "sandbox directory survived cleanup");
  }
});

test("golden output carries no host path, wall-clock time or uuid", async () => {
  const { documents, sandbox } = await fullGeneration();
  const json = stableStringify(documents);

  assert.equal(json.includes(sandbox.base), false, "sandbox path leaked into the golden data");
  assert.equal(json.includes(os.tmpdir()), false, "temp directory leaked into the golden data");
  assert.equal(json.includes("/Users/"), false, "home directory leaked into the golden data");
  assert.equal(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-/.test(json), false, "uuid-like value in golden data");

  const dates = json.match(/"\d{4}-\d{2}-\d{2}T[0-9:.]+Z"/g) ?? [];
  assert.ok(dates.length > 0, "expected commit timestamps");
  for (const date of dates) {
    const day = date.slice(1, 11);
    assert.ok(day === "2023-11-14" || day === "2023-11-15", `unexpected fixture date ${date}`);
  }
});

test("checked-in golden matches a fresh generation", async (t) => {
  const { documents, manifest } = await fullGeneration();
  const golden = await loadGoldenSet(DEFAULT_GOLDEN_DIR);
  assert.ok(golden.size > 0, `no golden documents in ${DEFAULT_GOLDEN_DIR}`);

  const manifestRaw = JSON.parse(
    await import("node:fs/promises").then((fs) => fs.readFile(path.join(DEFAULT_GOLDEN_DIR, "manifest.json"), "utf8")),
  );
  if (manifestRaw.referenceCommit !== manifest.referenceCommit) {
    t.skip(
      `golden recorded at ${manifestRaw.referenceCommit ?? "unknown"}, HEAD is ${manifest.referenceCommit} — regenerate before trusting this comparison`,
    );
    return;
  }

  const actual = Object.fromEntries(documents.map((document) => [document.scenario, document]));
  const report = compareGoldenSet({ golden, actual });
  assert.equal(report.equal, true, JSON.stringify(report.reports.filter((one) => !one.equal), null, 2));
  assert.equal(golden.size, documents.length, "golden directory holds one document per scenario");
});

test("repository discovery: shapes, duplicate id and the 100 cap", async () => {
  const { documents } = await fullGeneration();
  const scenario = byScenario(documents);

  // Root + worktree (.git file) + submodule (.git file) + unborn + duplicate id.
  const repos = resultOf(scenario.get("repos-shape"), "repos").body.repos;
  assert.deepEqual(
    repos.map((repo) => repo.id).sort(),
    ["alpha", "beta", "fixture-root", "fixture-root-2", "linked", "sub"],
  );
  assert.equal(repos.find((repo) => repo.id === "fixture-root-2").name, "fixture-root");

  // Submodule clone keeps its origin refs; `origin/HEAD` shortens to `origin`.
  const subBranches = resultOf(scenario.get("repos-shape"), "sub:branches").body.branches;
  assert.deepEqual(
    subBranches.map((branch) => `${branch.name}:${branch.remote ? "remote" : "local"}`).sort(),
    ["main:local", "origin/main:remote", "origin:remote"],
  );

  const capped = resultOf(scenario.get("repos-cap"), "repos:shape");
  assert.equal(capped.count, 100, "discovery must stop at 100 entries");
  assert.equal(capped.firstId, "fixture-root");
  assert.equal(capped.lastId, "repo-098");
  assert.equal(capped.includesRepo100, false);
  assert.equal(capped.includesPlainDir, false);
  assert.equal(capped.includesRoot, true);
});

test("unborn HEAD, staged first commit and untracked file expansion", async () => {
  const { documents } = await fullGeneration();
  const scenario = byScenario(documents).get("unborn");

  assert.equal(resultOf(scenario, "unborn:repos").body.repos[0].branch, null);
  assert.equal(resultOf(scenario, "unborn:repos").body.repos[0].lastCommit, null);
  assert.deepEqual(resultOf(scenario, "unborn:branches").body.branches, []);

  const log = resultOf(scenario, "unborn:log");
  assert.equal(log.status, 502);
  assert.match(log.body.error, /ambiguous argument 'HEAD'/);

  // Quirk: work/file refuses to expand an untracked file even though work/diff has it.
  const untrackedFile = resultOf(scenario, "unborn:file-untracked").body;
  assert.deepEqual([untrackedFile.old, untrackedFile.new], [null, null]);
  assert.match(resultOf(scenario, "unborn:diff-untracked").body.hunks[0].lines[0].text, /untracked content/);

  assert.deepEqual(resultOf(scenario, "unborn:commit").body, { ok: true });
  const after = resultOf(scenario, "unborn:state-after");
  assert.equal(after.hasHead, true);
  assert.deepEqual(after.staged, []);
  assert.deepEqual(after.trackedFiles, ["staged.txt"]);
});

test("size caps pin the work-side gap and the commit-side maxBuffer hole", async () => {
  const { documents } = await fullGeneration();
  const scenario = byScenario(documents).get("caps");

  const workBig = resultOf(scenario, "caps:work-diff:big-diff.txt").body;
  assert.equal(workBig.tooLarge, true);
  assert.equal(workBig.hunkCount, 0);
  assert.equal(workBig.counts, null);

  // Known Node behaviour: the commit diff is buffered at CAP+1024 and comes back empty.
  const commitBig = resultOf(scenario, "caps:commit-diff:big-diff.txt").body;
  assert.equal(commitBig.tooLarge, false);
  assert.equal(commitBig.bytes, 0);
  assert.deepEqual(commitBig.counts, { additions: 0, deletions: 0 });

  // The content cap is byte based: exactly 1e6 ASCII chars pass, 1.2MB of CJK does not.
  const exact = resultOf(scenario, "caps:commit-file:content-exact.txt").body;
  assert.equal(exact.tooLarge, false);
  assert.equal(exact.textLength, 1_000_000);
  assert.equal(resultOf(scenario, "caps:commit-file:multibyte.txt").body.tooLarge, true);

  // Invalid UTF-8 survives as replacement characters rather than throwing.
  assert.equal(resultOf(scenario, "caps:work-file:invalid.bin").body.replacementChars, 2);
});

test("exotic paths round-trip through status, diff and file endpoints", async () => {
  const { documents } = await fullGeneration();
  const scenario = byScenario(documents).get("paths-unicode");
  const paths = resultOf(scenario, "paths:commit-1").body.files.map((file) => file.path);

  for (const expected of [
    "with space.txt",
    "中文-文件名.txt",
    'quote"inside.txt',
    "back\\slash.txt",
    "line\nbreak.txt",
    "mixed dir/日本語 file.txt",
  ]) {
    assert.ok(paths.includes(expected), `missing path ${JSON.stringify(expected)}`);
  }
  assert.equal(resultOf(scenario, "paths:work-file-untracked").body.new, null);
  assert.equal(resultOf(scenario, "paths:invalid-traversal").status, 400);
  assert.equal(resultOf(scenario, "paths:invalid-absolute").status, 400);
});

test("history paging, search projection and branch selection", async () => {
  const { documents } = await fullGeneration();
  const scenario = byScenario(documents).get("history-paging");

  const page = resultOf(scenario, "paging:page-1").body;
  assert.equal(page.commits.length, 100);
  assert.equal(page.hasMore, true);
  assert.equal(new Set(page.commits.map((commit) => commit.sha)).size, 100);
  assert.equal(resultOf(scenario, "paging:beyond-end").body.count, 0);
  assert.equal(resultOf(scenario, "paging:negative-skip").body.count, 100);
  assert.equal(resultOf(scenario, "paging:branch-missing").status, 502);

  const search = resultOf(scenario, "search:author").body;
  assert.equal(search.commits.length, 5);
  for (const commit of search.commits) {
    assert.equal(typeof commit.sourceBranch, "string", "search entries must carry sourceBranch");
  }
  assert.equal(resultOf(scenario, "search:all-matches").body.count, 100);
  assert.equal(resultOf(scenario, "search:all-matches").body.hasMore, true);
  assert.equal(resultOf(scenario, "search:too-long").status, 400);
});

test("checkout blocks on every dirty shape without moving HEAD", async () => {
  const { documents } = await fullGeneration();
  const scenario = byScenario(documents).get("checkout-dirty");

  const variants = ["v-unstaged", "v-staged", "v-untracked", "v-rename", "v-staged-delete", "v-unstaged-delete"];
  for (const variant of variants) {
    const checkout = resultOf(scenario, `${variant}:checkout`);
    assert.equal(checkout.status, 409, `${variant} should be blocked`);
    assert.match(checkout.body.error, /^Checkout blocked:/);
    const before = resultOf(scenario, `${variant}:state-before`);
    const after = resultOf(scenario, `${variant}:state-after`);
    assert.equal(before.head, after.head, `${variant} moved HEAD while blocked`);
    assert.deepEqual(after.staged, before.staged);
  }

  const clean = resultOf(scenario, "v-clean:checkout");
  assert.equal(clean.status, 200);
  assert.deepEqual(clean.body, { branch: "other", created: false, ok: true });
});

test("write operations record their side effects", async () => {
  const { documents } = await fullGeneration();
  const scenario = byScenario(documents).get("write-ops");

  // add-untracked expands the directory and refuses a second call.
  assert.deepEqual(resultOf(scenario, "add:directory").body, { file: "notes", ok: true });
  const again = resultOf(scenario, "add:directory-again");
  assert.equal(again.status, 400);
  assert.match(again.body.error, /directory contains tracked changes/);

  // commit with nothing staged is a 400 and leaves the tree alone.
  const empty = resultOf(scenario, "untracked-only:commit");
  assert.equal(empty.status, 400);
  assert.match(empty.body.error, /no tracked changes to commit/);
  // A mixed worktree commits only what was staged; the untracked file stays behind.
  const mixed = resultOf(scenario, "mixed:state-after");
  assert.deepEqual(mixed.staged, []);
  assert.deepEqual(mixed.status, ["?? loose.txt"]);

  // Mode-only change is committed without touching content.
  const chmod = resultOf(scenario, "chmod:state-after");
  assert.deepEqual(chmod.status, []);
});

test("comparator accepts a matching dump and reports deviations without mutating the reference", async () => {
  const { documents } = await fullGeneration();
  const golden = await loadGoldenSet(DEFAULT_GOLDEN_DIR);
  assert.ok(golden.size > 0);

  // A dump shaped like the one a Rust implementation would emit.
  const actual = Object.fromEntries(documents.map((document) => [document.scenario, { ...document }]));
  assert.equal(compareGoldenSet({ golden, actual }).equal, true);

  // Perturb one result: the comparator must fail and name the scenario.
  const broken = structuredClone(actual);
  const firstScenario = Object.keys(broken)[0];
  const target = broken[firstScenario].observations[0];
  const patched = structuredClone(target.result);
  if (patched.body && typeof patched.body === "object") patched.body.__mutated = true;
  else patched.__mutated = true;
  broken[firstScenario].observations = [
    { ...target, result: patched },
    ...broken[firstScenario].observations.slice(1),
  ];

  const report = compareGoldenSet({ golden, actual: broken, only: [firstScenario] });
  assert.equal(report.equal, false);
  assert.equal(report.reports.length, 1);
  assert.ok(report.reports[0].differences.length > 0, "expected a recorded difference");

  // The reference set on disk is untouched.
  const reread = await loadGoldenSet(DEFAULT_GOLDEN_DIR);
  assert.equal(stableStringify([...reread.values()]), stableStringify([...golden.values()]));
  const files = (await readdir(DEFAULT_GOLDEN_DIR)).filter((entry) => entry.endsWith(".json"));
  assert.equal(files.length, golden.size + 1, "golden directory holds one file per scenario plus manifest.json");
});

test("generator refuses unknown scenario names", async () => {
  await assert.rejects(generateGolden({ only: ["does-not-exist"] }), /unknown scenario/);
});
