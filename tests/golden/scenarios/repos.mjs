/**
 * Repository discovery fixtures: root/unborn/detached shapes, duplicate ids,
 * the 100-repository cap and failure modes of the root itself.
 */

import { chmod, mkdir, rm, writeFile } from "node:fs/promises";
import path from "node:path";

import { commit, commitFile, git, initRepo } from "../lib/git.mjs";
import { apiObservation, describeError, moduleObservation, startFixtureServer } from "../lib/observe.mjs";

/**
 * Root repo + worktree (.git file) + submodule (.git file) + unborn repo +
 * a nested directory whose basename collides with the root.
 *
 * This is the scenario that pins `listRepos` id derivation and dedupe.
 */
async function prepareShape(ctx) {
  const root = await initRepo(ctx, "repos-shape/fixture-root");
  await commitFile(ctx, root, "root.txt", "root repo\n", "Root repo initial", { date: ctx.nextDate() });

  const alpha = await initRepo(ctx, "repos-shape/fixture-root/alpha");
  await commitFile(ctx, alpha, "a.txt", "alpha\n", "Alpha initial", { date: ctx.nextDate() });

  // Worktree checkouts carry a `.git` file instead of a directory.
  await git(alpha, [
    "worktree",
    "add",
    "--quiet",
    "-b",
    "linked-branch",
    ctx.path("repos-shape/fixture-root/linked"),
  ]);

  // Unborn repository: `.git` exists but HEAD has no commit.
  await initRepo(ctx, "repos-shape/fixture-root/beta");

  // Submodule checkouts also carry a `.git` file.
  const subSource = await initRepo(ctx, "sources/sub-src");
  await commitFile(ctx, subSource, "sub.txt", "submodule payload\n", "Submodule source", { date: ctx.nextDate() });
  await git(root, ["-c", "protocol.file.allow=always", "submodule", "add", "--quiet", subSource, "sub"]);
  // `.gitmodules` would record the per-run sandbox path, which makes the commit
  // that references the gitlink non-deterministic. Drop the file, keep the gitlink.
  await git(root, ["rm", "--quiet", "--cached", ".gitmodules"]);
  await rm(path.join(root, ".gitmodules"));
  await commit(root, "Add submodule", { date: ctx.nextDate() });

  // Direct child with the same basename as the root: duplicate id source.
  const duplicate = await initRepo(ctx, "repos-shape/fixture-root/fixture-root");
  await commitFile(ctx, duplicate, "dup.txt", "duplicate id\n", "Duplicate id", { date: ctx.nextDate() });

  // Plain directory, must be ignored by discovery.
  await mkdir(ctx.path("repos-shape/fixture-root/notes"), { recursive: true });
  await writeFile(ctx.path("repos-shape/fixture-root/notes/todo.md"), "not a repo\n");

  return {
    root,
    fixtures: {
      layout: [
        "fixture-root/            (root, repo, .git dir)",
        "fixture-root/root.txt",
        "fixture-root/alpha/       (repo, .git dir, has commit)",
        "fixture-root/beta/        (repo, unborn HEAD)",
        "fixture-root/linked/      (worktree, .git file, branch linked-branch)",
        "fixture-root/sub/         (submodule, .git file)",
        "fixture-root/fixture-root/  (repo whose basename equals the root basename)",
        "fixture-root/notes/       (plain directory)",
      ],
      duplicateId: { root: "fixture-root", child: "fixture-root-2" },
    },
  };
}

async function observeShape(ctx, fixture, server) {
  const observations = [];
  observations.push(await apiObservation(server.url, "repos", { path: "/api/repos" }));
  for (const id of ["fixture-root", "alpha", "beta", "fixture-root-2", "linked", "sub"]) {
    observations.push(await apiObservation(server.url, `${id}:branches`, { path: `/api/repo/${id}/branches` }));
    observations.push(await apiObservation(server.url, `${id}:log`, { path: `/api/repo/${id}/log` }));
  }
  observations.push(await apiObservation(server.url, "repos:unknown", { path: "/api/repo/does-not-exist/log" }));
  return observations;
}

/** 105 candidate directories, cap must cut the list at 100. */
async function prepareCap(ctx) {
  const root = await initRepo(ctx, "repos-cap/fixture-root");
  await commitFile(ctx, root, "root.txt", "root\n", "Root", { date: ctx.nextDate() });

  for (let index = 0; index < 3; index += 1) {
    const name = `repo-${String(index).padStart(3, "0")}`;
    const repo = await initRepo(ctx, `repos-cap/fixture-root/${name}`);
    await commitFile(ctx, repo, "f.txt", `${name}\n`, `${name} initial`, { date: ctx.nextDate() });
  }
  // `repoMeta` tolerates metadata failures, so empty `.git` directories still
  // count as repositories — this is the documented Node behaviour.
  for (let index = 3; index < 105; index += 1) {
    const name = `repo-${String(index).padStart(3, "0")}`;
    await mkdir(ctx.path("repos-cap/fixture-root", name, ".git"), { recursive: true });
  }
  await mkdir(ctx.path("repos-cap/fixture-root/zzz-not-a-repo"), { recursive: true });

  return {
    root,
    fixtures: {
      layout: "fixture-root/ + repo-000..repo-104 (repo-000..002 real, rest only an empty .git dir) + zzz-not-a-repo/",
      candidateCount: 106,
      cap: 100,
      expectedShape: "root + repo-000..repo-098 (100 entries total); repo-099..repo-104 and zzz-not-a-repo are dropped by the cap",
    },
  };
}

async function observeCap(ctx, fixture, server) {
  const observation = await apiObservation(server.url, "repos", { path: "/api/repos" });
  const repos = observation.result.body?.repos ?? [];
  const ids = repos.map((repo) => repo.id);
  return [
    observation,
    moduleObservation("repos:shape", "count + first/last id + excluded ids", {
      count: repos.length,
      firstId: ids[0] ?? null,
      lastId: ids[ids.length - 1] ?? null,
      includesRepo100: ids.includes("repo-100"),
      includesPlainDir: ids.includes("zzz-not-a-repo"),
      includesRoot: ids.includes("fixture-root"),
    }),
  ];
}

/** Root missing / root is a file / root unreadable. */
async function prepareRootFailures(ctx) {
  const missing = ctx.path("repos-root-failure/missing");
  const notADir = ctx.path("repos-root-failure/not-a-dir");
  await ctx.write("repos-root-failure/not-a-dir", "this is a file\n");
  const unreadable = await initRepo(ctx, "repos-root-failure/unreadable");
  await chmod(unreadable, 0o000);
  return { root: null, fixtures: { missing, notADir, unreadable } };
}

async function observeRootFailures(ctx, fixture, server, backend) {
  const observations = [];

  const attempt = async (id, call, fn) => {
    try {
      observations.push(moduleObservation(id, call, await fn()));
    } catch (error) {
      observations.push(moduleObservation(id, call, { error: describeError(error) }));
    }
  };

  await attempt("listRepos:missing", "listRepos(<missing dir>)", () => backend.listRepos(fixture.missing));
  await attempt("listRepos:file", "listRepos(<file>)", () => backend.listRepos(fixture.notADir));
  await attempt("startServer:file", "startServer({root: <file>})", () =>
    backend.startServerValidation(fixture.notADir),
  );

  const uid = typeof process.getuid === "function" ? process.getuid() : 0;
  try {
    if (uid !== 0) {
      await attempt("listRepos:unreadable", "listRepos(<dir mode 000>)", () => backend.listRepos(fixture.unreadable));
      await attempt("startServer:missing-root", "startServer({root: <missing>})", () =>
        backend.startServerValidation(fixture.missing),
      );
    }
  } finally {
    await chmod(fixture.unreadable, 0o755);
  }

  return observations;
}

export const repoScenarios = [
  {
    name: "repos-shape",
    description: "root/unborn/detached/duplicate-id discovery over .git dirs, worktrees and submodules",
    server: true,
    prepare: prepareShape,
    observe: observeShape,
  },
  {
    name: "repos-cap",
    description: "discovery caps the list at 100 entries and sorts children by directory name",
    server: true,
    prepare: prepareCap,
    observe: observeCap,
  },
  {
    name: "repos-root-failure",
    description: "missing root, root that is a file and unreadable root",
    server: false,
    prepare: prepareRootFailures,
    observe: observeRootFailures,
  },
];

export { startFixtureServer };
export const repoScenarioHelpers = { path };
