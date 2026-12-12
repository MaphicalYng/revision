/**
 * Working-tree fixtures: the full staged/unstaged/untracked matrix, diff and
 * file expansion for every status code, request validation and the side
 * effects of each write operation.
 *
 * Read-only observations come first; every mutation records the repository
 * state before and after so the golden data pins the side effect, not just the
 * HTTP response.
 */

import { chmod } from "node:fs/promises";

import { commit, git, initRepo, stage, writeFileAt } from "../lib/git.mjs";
import { apiObservation, stateObservation } from "../lib/observe.mjs";

const WORK_FILES = [
  "tracked.txt",
  "both.txt",
  "dir/tracked2.txt",
  "gone.txt",
  "deleted-unstaged.txt",
  "rename-old.txt",
  "mixed/tracked-inside.txt",
];

async function prepareWorkMatrix(ctx) {
  const root = await initRepo(ctx, "work/fixture-root");
  for (const name of WORK_FILES) await writeFileAt(ctx, root, name, `seed ${name}\n`);
  await stage(root, ...WORK_FILES);
  const base = await commit(root, "Seed working tree matrix", { date: ctx.nextDate() });

  // Staged modification.
  await writeFileAt(ctx, root, "tracked.txt", "seed tracked.txt\nstaged line\n");
  await stage(root, "tracked.txt");

  // Unstaged modification.
  await writeFileAt(ctx, root, "dir/tracked2.txt", "seed dir/tracked2.txt\nunstaged line\n");

  // Staged AND unstaged modification of the same file.
  await writeFileAt(ctx, root, "both.txt", "seed both.txt\nstaged line\n");
  await stage(root, "both.txt");
  await writeFileAt(ctx, root, "both.txt", "seed both.txt\nstaged line\nworktree line\n");

  // Staged deletion and unstaged deletion.
  await git(root, ["rm", "--quiet", "gone.txt"]);
  await git(root, ["rm", "--quiet", "--cached", "--force", "deleted-unstaged.txt"]);
  await git(root, ["reset", "--quiet", "HEAD", "--", "deleted-unstaged.txt"]);
  await git(root, ["rm", "--quiet", "--force", "deleted-unstaged.txt"]);

  // Staged rename.
  await git(root, ["mv", "rename-old.txt", "rename-new.txt"]);

  // Staged additions.
  await writeFileAt(ctx, root, "added-dir/one.txt", "added one\n");
  await writeFileAt(ctx, root, "added-dir/two.txt", "added two\n");
  await stage(root, "added-dir");

  // Untracked tree, both pure and mixed with a tracked change.
  await writeFileAt(ctx, root, "pure-untracked/a.txt", "pure a\n");
  await writeFileAt(ctx, root, "pure-untracked/nested/b.txt", "pure b\n");
  await writeFileAt(ctx, root, "mixed/untracked-inside.txt", "mixed untracked\n");
  await writeFileAt(ctx, root, "mixed/tracked-inside.txt", "seed mixed/tracked-inside.txt\nmixed line\n");

  return {
    root,
    fixtures: {
      baseCommit: base,
      layout: {
        "tracked.txt": "M  (staged)",
        "dir/tracked2.txt": " M (unstaged)",
        "both.txt": "MM",
        "gone.txt": "D  (staged deletion)",
        "deleted-unstaged.txt": " D (unstaged deletion)",
        "rename-new.txt": "R  from rename-old.txt",
        "added-dir/": "A  one.txt, two.txt",
        "pure-untracked/": "?? a.txt, nested/b.txt",
        "mixed/": " M tracked-inside.txt + ?? untracked-inside.txt",
      },
    },
  };
}

async function observeWorkMatrix(ctx, fixture, server) {
  const base = "/api/repo/fixture-root";
  const q = (path) => `?file=${encodeURIComponent(path)}`;
  const observations = [];

  observations.push(await apiObservation(server.url, "work:status", { path: `${base}/work` }));

  for (const path of [
    "tracked.txt",
    "dir/tracked2.txt",
    "both.txt",
    "gone.txt",
    "deleted-unstaged.txt",
    "rename-new.txt",
    "added-dir/one.txt",
    "pure-untracked/a.txt",
    "mixed/untracked-inside.txt",
  ]) {
    observations.push(await apiObservation(server.url, `work:diff:${path}`, { path: `${base}/work/diff${q(path)}` }));
  }
  observations.push(
    await apiObservation(server.url, "work:diff-directory", { path: `${base}/work/diff${q("pure-untracked")}` }),
  );

  for (const path of ["tracked.txt", "gone.txt", "deleted-unstaged.txt", "rename-new.txt", "added-dir/one.txt"]) {
    observations.push(await apiObservation(server.url, `work:file:${path}`, { path: `${base}/work/file${q(path)}` }));
  }

  // Request validation. These must not mutate anything.
  const reject = async (id, options) => {
    observations.push(await apiObservation(server.url, id, options));
  };
  await reject("work:reject-add-tracked", {
    method: "POST",
    path: `${base}/work/untracked${q("tracked.txt")}`,
  });
  await reject("work:reject-add-mixed-dir", { method: "POST", path: `${base}/work/untracked${q("mixed")}` });
  await reject("work:reject-add-absent", { method: "POST", path: `${base}/work/untracked${q("absent.txt")}` });
  await reject("work:reject-add-no-file", { method: "POST", path: `${base}/work/untracked` });
  await reject("work:reject-delete-tracked", { method: "DELETE", path: `${base}/work/untracked${q("tracked.txt")}` });
  await reject("work:reject-delete-absent", { method: "DELETE", path: `${base}/work/untracked${q("absent.txt")}` });
  await reject("work:reject-unstage-deletion", { method: "DELETE", path: `${base}/work/added${q("gone.txt")}` });
  await reject("work:reject-unstage-mixed", { method: "DELETE", path: `${base}/work/added${q("mixed")}` });
  await reject("work:reject-unstage-absent", { method: "DELETE", path: `${base}/work/added${q("absent.txt")}` });

  await reject("work:commit-empty-message", {
    method: "POST",
    path: `${base}/work/commit`,
    body: { message: "" },
  });
  await reject("work:commit-whitespace-message", {
    method: "POST",
    path: `${base}/work/commit`,
    body: { message: "   \n\t " },
  });
  await reject("work:commit-message-too-long", {
    method: "POST",
    path: `${base}/work/commit`,
    body: { message: "m".repeat(10001) },
  });
  await reject("work:commit-message-not-string", {
    method: "POST",
    path: `${base}/work/commit`,
    body: { message: 42 },
  });
  await reject("work:commit-array-body", { method: "POST", path: `${base}/work/commit`, body: [1, 2, 3] });
  await reject("work:commit-invalid-json", { method: "POST", path: `${base}/work/commit`, body: "{not json" });
  await reject("work:commit-oversized-body", {
    method: "POST",
    path: `${base}/work/commit`,
    body: JSON.stringify({ message: "x".repeat(70 * 1024) }),
  });

  // A real commit: staged + tracked changes are committed, untracked files stay.
  observations.push(await stateObservation("work:state-before-commit", fixture.root));
  observations.push(
    await apiObservation(server.url, "work:commit", {
      method: "POST",
      path: `${base}/work/commit`,
      body: { message: "  Commit the working tree  \n" },
    }),
  );
  observations.push(await stateObservation("work:state-after-commit", fixture.root));
  observations.push(await apiObservation(server.url, "work:status-after-commit", { path: `${base}/work` }));
  observations.push(await apiObservation(server.url, "work:repos-after", { path: "/api/repos" }));
  return observations;
}

// ------------------------------------------------------------ write ops ---

async function prepareWriteOps(ctx) {
  const root = await ctx.mkdir("write/fixture-root");
  const fixtures = { root };

  // A. Add an untracked directory to the index.
  const addRepo = await initRepo(ctx, "write/fixture-root/add-untracked");
  await writeFileAt(ctx, addRepo, "keep.txt", "keep\n");
  await stage(addRepo, "keep.txt");
  await commit(addRepo, "Base", { date: ctx.nextDate() });
  await writeFileAt(ctx, addRepo, "notes/a.md", "a\n");
  await writeFileAt(ctx, addRepo, "notes/nested/b.md", "b\n");
  fixtures.addRepo = addRepo;

  // B. Unstage newly added paths.
  const unstageRepo = await initRepo(ctx, "write/fixture-root/unstage-added");
  await writeFileAt(ctx, unstageRepo, "base.txt", "base\n");
  await stage(unstageRepo, "base.txt");
  await commit(unstageRepo, "Base", { date: ctx.nextDate() });
  await writeFileAt(ctx, unstageRepo, "newfile.txt", "new\n");
  await writeFileAt(ctx, unstageRepo, "newdir/x.txt", "x\n");
  await stage(unstageRepo, "newfile.txt", "newdir");
  fixtures.unstageRepo = unstageRepo;

  // C. Remove untracked files.
  const removeRepo = await initRepo(ctx, "write/fixture-root/remove-untracked");
  await writeFileAt(ctx, removeRepo, "keep.txt", "keep\n");
  await stage(removeRepo, "keep.txt");
  await commit(removeRepo, "Base", { date: ctx.nextDate() });
  await writeFileAt(ctx, removeRepo, "one.txt", "one\n");
  await writeFileAt(ctx, removeRepo, "tree/leaf.txt", "leaf\n");
  fixtures.removeRepo = removeRepo;

  // D. Commit with nothing but untracked changes.
  const untrackedOnlyRepo = await initRepo(ctx, "write/fixture-root/commit-untracked-only");
  await writeFileAt(ctx, untrackedOnlyRepo, "base.txt", "base\n");
  await stage(untrackedOnlyRepo, "base.txt");
  await commit(untrackedOnlyRepo, "Base", { date: ctx.nextDate() });
  await writeFileAt(ctx, untrackedOnlyRepo, "loose.txt", "loose\n");
  fixtures.untrackedOnlyRepo = untrackedOnlyRepo;

  // E. Commit staged additions together with tracked modifications.
  const mixedRepo = await initRepo(ctx, "write/fixture-root/commit-mixed");
  await writeFileAt(ctx, mixedRepo, "base.txt", "base\n");
  await stage(mixedRepo, "base.txt");
  await commit(mixedRepo, "Base", { date: ctx.nextDate() });
  await writeFileAt(ctx, mixedRepo, "staged-new.txt", "staged new\n");
  await stage(mixedRepo, "staged-new.txt");
  await writeFileAt(ctx, mixedRepo, "base.txt", "base\nunstaged tracked edit\n");
  await writeFileAt(ctx, mixedRepo, "loose.txt", "loose\n");
  fixtures.mixedRepo = mixedRepo;

  // F. Executable bit round-trip, to make sure `commit -a` sees mode changes.
  const modeRepo = await initRepo(ctx, "write/fixture-root/chmod");
  await writeFileAt(ctx, modeRepo, "tool.sh", "#!/bin/sh\necho hi\n");
  await stage(modeRepo, "tool.sh");
  await commit(modeRepo, "Base", { date: ctx.nextDate() });
  await chmod(`${modeRepo}/tool.sh`, 0o755);
  fixtures.modeRepo = modeRepo;

  return { root, fixtures };
}

async function observeWriteOps(ctx, fixture, server) {
  const observations = [];
  const at = (id) => `/api/repo/${encodeURIComponent(id)}`;
  const q = (path) => `?file=${encodeURIComponent(path)}`;

  // A. POST /work/untracked on a directory stages every file beneath it.
  observations.push(await stateObservation("add:state-before", fixture.addRepo));
  observations.push(
    await apiObservation(server.url, "add:directory", {
      method: "POST",
      path: `${at("add-untracked")}/work/untracked${q("notes")}`,
    }),
  );
  observations.push(await stateObservation("add:state-after", fixture.addRepo));
  observations.push(
    await apiObservation(server.url, "add:directory-again", {
      method: "POST",
      path: `${at("add-untracked")}/work/untracked${q("notes")}`,
    }),
  );
  observations.push(
    await apiObservation(server.url, "add:single-file", {
      method: "POST",
      path: `${at("add-untracked")}/work/untracked${q("notes/a.md")}`,
    }),
  );

  // B. DELETE /work/added unstages a newly added directory, keeping the files.
  observations.push(await stateObservation("unstage:state-before", fixture.unstageRepo));
  observations.push(
    await apiObservation(server.url, "unstage:directory", {
      method: "DELETE",
      path: `${at("unstage-added")}/work/added${q("newdir")}`,
    }),
  );
  observations.push(await stateObservation("unstage:state-after", fixture.unstageRepo));
  observations.push(
    await apiObservation(server.url, "unstage:directory-again", {
      method: "DELETE",
      path: `${at("unstage-added")}/work/added${q("newdir")}`,
    }),
  );

  // C. DELETE /work/untracked removes files from disk (and what it does to a directory).
  observations.push(await stateObservation("remove:state-before", fixture.removeRepo));
  observations.push(
    await apiObservation(server.url, "remove:file", {
      method: "DELETE",
      path: `${at("remove-untracked")}/work/untracked${q("one.txt")}`,
    }),
  );
  observations.push(await stateObservation("remove:state-after-file", fixture.removeRepo));
  observations.push(
    await apiObservation(server.url, "remove:directory", {
      method: "DELETE",
      path: `${at("remove-untracked")}/work/untracked${q("tree")}`,
    }),
  );
  observations.push(await stateObservation("remove:state-after-directory", fixture.removeRepo));

  // D. Commit with only untracked changes is rejected.
  observations.push(await stateObservation("untracked-only:state", fixture.untrackedOnlyRepo));
  observations.push(
    await apiObservation(server.url, "untracked-only:commit", {
      method: "POST",
      path: `${at("commit-untracked-only")}/work/commit`,
      body: { message: "nothing tracked" },
    }),
  );
  observations.push(await stateObservation("untracked-only:state-after", fixture.untrackedOnlyRepo));

  // E. A successful mixed commit includes staged additions but never untracked files.
  observations.push(await stateObservation("mixed:state-before", fixture.mixedRepo));
  observations.push(
    await apiObservation(server.url, "mixed:commit", {
      method: "POST",
      path: `${at("commit-mixed")}/work/commit`,
      body: { message: "Mixed commit" },
    }),
  );
  observations.push(await stateObservation("mixed:state-after", fixture.mixedRepo));

  // F. Mode-only change is committed by `commit -a`.
  observations.push(await stateObservation("chmod:state-before", fixture.modeRepo));
  observations.push(
    await apiObservation(server.url, "chmod:commit", {
      method: "POST",
      path: `${at("chmod")}/work/commit`,
      body: { message: "Mode only" },
    }),
  );
  observations.push(await stateObservation("chmod:state-after", fixture.modeRepo));

  return observations;
}

export const worktreeScenarios = [
  {
    name: "work-matrix",
    description: "staged/unstaged/untracked matrix, per-status diffs and file expansion, request validation",
    server: true,
    prepare: prepareWorkMatrix,
    observe: observeWorkMatrix,
  },
  {
    name: "write-ops",
    description: "side effects of add-untracked, unstage-added, remove-untracked and commit",
    server: true,
    prepare: prepareWriteOps,
    observe: observeWriteOps,
  },
];
