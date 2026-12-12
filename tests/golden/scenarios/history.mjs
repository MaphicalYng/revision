/**
 * History fixtures: root commit, merge commit, unborn branch, detached HEAD,
 * local/remote branch listing and log search pagination.
 *
 * All commits are created with fixed identities and a monotonic date counter,
 * so object IDs are reproducible. The 110-commit repository is written through
 * a single `git fast-import` stream to keep generation fast and byte-stable.
 */

import { commit, commitFile, git, gitInput, initRepo, stage, writeFileAt } from "../lib/git.mjs";
import {
  apiObservation,
  describeError,
  moduleObservation,
  stateObservation,
  summarizeLogPage,
} from "../lib/observe.mjs";

// ------------------------------------------------------------- unborn ---

async function prepareUnborn(ctx) {
  const root = await initRepo(ctx, "unborn/fixture-root");
  await writeFileAt(ctx, root, "staged.txt", "staged content\n");
  await stage(root, "staged.txt");
  await writeFileAt(ctx, root, "loose.txt", "untracked content\n");
  await writeFileAt(ctx, root, "nested/one.txt", "nested untracked\n");
  return {
    root,
    fixtures: {
      layout: "repository with an unborn HEAD: staged.txt staged (A), loose.txt and nested/one.txt untracked",
    },
  };
}

async function observeUnborn(ctx, fixture, server) {
  const base = "/api/repo/fixture-root";
  const observations = [];
  observations.push(await apiObservation(server.url, "unborn:repos", { path: "/api/repos" }));
  for (const [id, path] of [
    ["unborn:branches", `${base}/branches`],
    ["unborn:log", `${base}/log`],
    ["unborn:work", `${base}/work`],
    ["unborn:diff-staged", `${base}/work/diff?file=staged.txt`],
    ["unborn:diff-untracked", `${base}/work/diff?file=loose.txt`],
    ["unborn:diff-untracked-nested", `${base}/work/diff?file=nested%2Fone.txt`],
    ["unborn:file-staged", `${base}/work/file?file=staged.txt`],
    ["unborn:file-untracked", `${base}/work/file?file=nested%2Fone.txt`],
    ["unborn:file-missing", `${base}/work/file?file=absent.txt`],
  ]) {
    observations.push(await apiObservation(server.url, id, { path }));
  }

  observations.push(await stateObservation("unborn:state-before", fixture.root));
  observations.push(
    await apiObservation(server.url, "unborn:commit", {
      method: "POST",
      path: `${base}/work/commit`,
      body: { message: "Initial commit" },
    }),
  );
  observations.push(await stateObservation("unborn:state-after", fixture.root));
  observations.push(await apiObservation(server.url, "unborn:work-after", { path: `${base}/work` }));
  observations.push(await apiObservation(server.url, "unborn:repos-after", { path: "/api/repos" }));
  return observations;
}

// ----------------------------------------------------------- detached ---

async function prepareDetached(ctx) {
  const root = await initRepo(ctx, "detached/fixture-root");
  const first = await commitFile(ctx, root, "one.txt", "one\n", "First commit", { date: ctx.nextDate() });
  await commitFile(ctx, root, "two.txt", "two\n", "Second commit", { date: ctx.nextDate() });
  await git(root, ["checkout", "--quiet", "--detach", first]);
  return { root, fixtures: { detachedAt: first, layout: "detached HEAD at the first of two commits" } };
}

async function observeDetached(ctx, fixture, server) {
  const base = "/api/repo/fixture-root";
  return [
    await apiObservation(server.url, "detached:repos", { path: "/api/repos" }),
    await apiObservation(server.url, "detached:branches", { path: `${base}/branches` }),
    await apiObservation(server.url, "detached:log", { path: `${base}/log` }),
    await apiObservation(server.url, "detached:commit", { path: `${base}/commit/${fixture.detachedAt}` }),
  ];
}

// --------------------------------------------------------- root+merge ---

async function prepareRootAndMerge(ctx) {
  const root = await initRepo(ctx, "detail/fixture-root");
  await writeFileAt(ctx, root, "a.txt", "alpha\n");
  await writeFileAt(ctx, root, "dir/b.txt", "bravo\n");
  await stage(root, "a.txt", "dir/b.txt");
  const c1 = await commit(root, "Root commit", { date: ctx.nextDate() });

  await writeFileAt(ctx, root, "a.txt", "alpha\nsecond line\n");
  await writeFileAt(ctx, root, "c.txt", "charlie\n");
  await git(root, ["rm", "--quiet", "dir/b.txt"]);
  await stage(root, "a.txt", "c.txt");
  const c2 = await commit(root, "Modify, add and delete", { date: ctx.nextDate() });

  await git(root, ["checkout", "--quiet", "-b", "feature", c1]);
  const feature = await commitFile(ctx, root, "feature.txt", "feature body\n", "Feature commit", {
    date: ctx.nextDate(),
  });
  await git(root, ["checkout", "--quiet", "main"]);
  const mainTip = await commitFile(ctx, root, "other.txt", "main body\n", "Main commit", { date: ctx.nextDate() });
  await git(root, ["merge", "--quiet", "--no-ff", "-m", "Merge feature", "feature"], { date: ctx.nextDate() });
  const merge = (await git(root, ["rev-parse", "HEAD"])).trim();

  return {
    root,
    fixtures: {
      rootCommit: c1,
      secondCommit: c2,
      featureCommit: feature,
      mainTip,
      mergeCommit: merge,
      layout: "root commit -> modify/add/delete -> branch feature -> merge --no-ff",
    },
  };
}

async function observeRootAndMerge(ctx, fixture, server) {
  const base = "/api/repo/fixture-root";
  const observations = [];
  const add = async (id, path, summarize) => {
    observations.push(await apiObservation(server.url, id, { path }, summarize));
  };

  await add("merge:commit-root", `${base}/commit/${fixture.rootCommit}`);
  await add("merge:commit-second", `${base}/commit/${fixture.secondCommit}`);
  await add("merge:commit-merge", `${base}/commit/${fixture.mergeCommit}`);
  await add("merge:commit-short-sha", `${base}/commit/${fixture.secondCommit.slice(0, 7)}`);
  await add("merge:commit-invalid-rev", `${base}/commit/ab`);
  await add("merge:commit-unknown-rev", `${base}/commit/ffffffff`);

  await add("merge:diff-root-add", `${base}/commit/${fixture.rootCommit}/diff?file=a.txt`);
  await add("merge:diff-second-modify", `${base}/commit/${fixture.secondCommit}/diff?file=a.txt`);
  await add("merge:diff-second-delete", `${base}/commit/${fixture.secondCommit}/diff?file=dir%2Fb.txt`);
  await add("merge:diff-merge-add", `${base}/commit/${fixture.mergeCommit}/diff?file=feature.txt`);
  await add("merge:diff-not-in-commit", `${base}/commit/${fixture.secondCommit}/diff?file=feature.txt`);

  await add("merge:file-root", `${base}/commit/${fixture.rootCommit}/file?file=a.txt`);
  await add("merge:file-deleted-old", `${base}/commit/${fixture.secondCommit}/file?file=dir%2Fb.txt`);
  await add("merge:file-merge", `${base}/commit/${fixture.mergeCommit}/file?file=feature.txt`);
  await add("merge:file-missing", `${base}/commit/${fixture.secondCommit}/file?file=nope.txt`);

  await add("merge:log", `${base}/log`);
  return observations;
}

// ------------------------------------------------------------ remotes ---

async function prepareRemotes(ctx) {
  const origin = await initRepo(ctx, "remotes/origin.git", { bare: true });
  const root = await initRepo(ctx, "remotes/fixture-root");
  const c1 = await commitFile(ctx, root, "a.txt", "alpha\n", "First commit", { date: ctx.nextDate() });
  await git(root, ["remote", "add", "origin", origin]);
  await git(root, ["push", "--quiet", "-u", "origin", "main"]);
  const c2 = await commitFile(ctx, root, "b.txt", "bravo\n", "Second commit", { date: ctx.nextDate() });
  await git(root, ["push", "--quiet", "origin", "main"]);
  // A remote branch with no local counterpart.
  await git(root, ["push", "--quiet", "origin", "main:refs/heads/feature"]);
  await git(root, ["fetch", "--quiet", "origin"]);
  await git(root, ["remote", "set-head", "origin", "-a"]);
  // A remote-tracking ref that outlives its remote configuration.
  await git(root, ["update-ref", "refs/remotes/gone/stuck", c2]);
  await git(root, ["branch", "--quiet", "--track", "feature", "origin/feature"]);

  return {
    root,
    fixtures: {
      origin: "<ROOT>/remotes/origin.git",
      firstCommit: c1,
      secondCommit: c2,
      layout: "origin bare remote + origin/main + origin/feature + stale refs/remotes/gone/stuck",
    },
  };
}

async function observeRemotes(ctx, fixture, server) {
  const base = "/api/repo/fixture-root";
  const observations = [];
  observations.push(await apiObservation(server.url, "remotes:branches", { path: `${base}/branches` }));
  observations.push(
    await apiObservation(server.url, "remotes:checkout-local", { method: "POST", path: `${base}/checkout?branch=feature` }),
  );
  observations.push(
    await apiObservation(server.url, "remotes:branches-after-local", { path: `${base}/branches` }),
  );
  observations.push(
    await apiObservation(server.url, "remotes:checkout-current", { method: "POST", path: `${base}/checkout?branch=feature` }),
  );
  observations.push(
    await apiObservation(server.url, "remotes:checkout-remote-tracked", {
      method: "POST",
      path: `${base}/checkout?branch=origin%2Fmain`,
    }),
  );
  observations.push(await stateObservation("remotes:state-after-tracked", fixture.root));
  observations.push(
    await apiObservation(server.url, "remotes:checkout-remote-orphan", {
      method: "POST",
      path: `${base}/checkout?branch=gone%2Fstuck`,
    }),
  );
  observations.push(await apiObservation(server.url, "remotes:branches-after-orphan", { path: `${base}/branches` }));
  observations.push(
    await apiObservation(server.url, "remotes:checkout-missing", { method: "POST", path: `${base}/checkout?branch=nope` }),
  );
  observations.push(
    await apiObservation(server.url, "remotes:checkout-empty", { method: "POST", path: `${base}/checkout?branch=` }),
  );
  observations.push(
    await apiObservation(server.url, "remotes:pull-missing", { method: "POST", path: `${base}/pull?branch=nope` }),
  );
  return observations;
}

// ----------------------------------------------------- history paging ---

/** Deterministic fast-import stream: 110 commits, an alias branch and origin/main. */
function fastImportStream(ctx) {
  const lines = [];
  // fast-import expects "<unix-seconds> <tz>", not git's "@<unix> <tz>" raw form.
  const authorDate = (index) => `${ctx.epoch + (index + 1) * 60} +0000`;
  for (let index = 0; index < 110; index += 1) {
    const ownWork = index >= 105;
    const subject = ownWork ? `Other work ${String(index).padStart(3, "0")}` : `Match golden history ${String(index).padStart(3, "0")}`;
    const message = `${subject}\n`;
    const author = ownWork ? "Second Author <second@example.com>" : "Golden Author <author@example.com>";
    lines.push("commit refs/heads/main");
    lines.push(`mark :${index + 1}`);
    lines.push(`author ${author} ${authorDate(index)}`);
    lines.push(`committer Golden Committer <committer@example.com> ${authorDate(index)}`);
    lines.push(`data ${Buffer.byteLength(message)}`);
    lines.push(message.trimEnd());
    if (index > 0) lines.push(`from :${index}`);
  }
  lines.push("reset refs/heads/alias");
  lines.push("from :110");
  lines.push("reset refs/remotes/origin/main");
  lines.push("from :110");
  lines.push("");
  return `${lines.join("\n")}\n`;
}

async function preparePaging(ctx) {
  const root = await initRepo(ctx, "paging/fixture-root");
  await gitInput(root, ["fast-import", "--quiet"], fastImportStream(ctx));
  await git(root, ["reset", "--hard", "--quiet", "refs/heads/main"]);
  await git(root, ["remote", "add", "origin", ctx.path("paging/origin.git")]);
  await git(root, ["update-ref", "refs/remotes/origin/main", "refs/heads/main"]);

  const shas = (await git(root, ["rev-list", "--reverse", "main"])).trim().split("\n");
  return {
    root,
    fixtures: {
      commitCount: shas.length,
      firstCommit: shas[0],
      lastCommit: shas[shas.length - 1],
      fifthCommit: shas[5],
      ownWorkStart: shas[105],
      layout:
        "110 commits: 105 'Match golden history NNN' by Golden Author, 5 'Other work NNN' by Second Author; refs/heads/main, refs/heads/alias and refs/remotes/origin/main all point at the tip",
    },
  };
}

async function observePaging(ctx, fixture, server, backend) {
  const base = "/api/repo/fixture-root";
  const observations = [];
  const add = async (id, query, summarize) => {
    observations.push(await apiObservation(server.url, id, { path: `${base}/log${query}` }, summarize));
  };

  const shortSha = fixture.fifthCommit.slice(0, 7);

  // First page keeps every field; later pages keep only the ordered sha list.
  await add("paging:page-1", "", undefined);
  await add("paging:page-2", "?skip=100", summarizeLogPage);
  await add("paging:tail", "?skip=105", summarizeLogPage);
  await add("paging:beyond-end", "?skip=1000", summarizeLogPage);
  await add("paging:negative-skip", "?skip=-3", summarizeLogPage);
  await add("paging:non-numeric-skip", "?skip=abc", summarizeLogPage);
  await add("paging:branch-alias", "?branch=alias", summarizeLogPage);
  await add("paging:branch-main", "?branch=main", summarizeLogPage);
  await add("paging:branch-missing", "?branch=nope", summarizeLogPage);
  await add("paging:branch-too-long", `?branch=${"x".repeat(301)}`, summarizeLogPage);

  await add("search:all-matches", "?q=golden+history", summarizeLogPage);
  await add("search:page-2", "?q=golden+history&skip=100", summarizeLogPage);
  await add("search:case-insensitive", "?q=GOLDEN+HISTORY", summarizeLogPage);
  // Full entries, including sourceBranch, which only the search path reports.
  await add("search:author", "?q=second+author");
  await add("search:email", "?q=second%40example.com", summarizeLogPage);
  await add("search:short-sha", `?q=${shortSha}`, summarizeLogPage);
  await add("search:full-sha", `?q=${fixture.fifthCommit}`, summarizeLogPage);
  await add("search:no-match", "?q=nothing-matches-this", summarizeLogPage);
  await add("search:too-long", `?q=${"y".repeat(301)}`, summarizeLogPage);
  await add("search:with-branch", "?q=other&branch=main", summarizeLogPage);
  await add("search:blank", "?q=++", summarizeLogPage);

  // Direct module calls pin behaviour that has no HTTP parameter.
  observations.push(
    moduleObservation("log:skip-0", "log(repo, HEAD, 0)", await backend.log(fixture.root, "HEAD", 0).then(projectLog)),
  );
  observations.push(
    moduleObservation(
      "log:skip-100",
      "log(repo, HEAD, 100)",
      await backend.log(fixture.root, "HEAD", 100).then(projectLog),
    ),
  );
  try {
    observations.push(
      moduleObservation(
        "branches:all",
        "branches(repo)",
        await backend
          .branches(fixture.root)
          .then((list) => list.map(({ name, current, remote }) => ({ name, current, remote }))),
      ),
    );
  } catch (error) {
    observations.push(moduleObservation("branches:all", "branches(repo)", { error: describeError(error) }));
  }
  return observations;
}

function projectLog(result) {
  return { count: result.commits.length, hasMore: result.hasMore, shas: result.commits.map((commit) => commit.sha) };
}

export const historyScenarios = [
  {
    name: "unborn",
    description: "unborn HEAD: status, diffs without a base revision and the first commit",
    server: true,
    prepare: prepareUnborn,
    observe: observeUnborn,
  },
  {
    name: "detached",
    description: "detached HEAD: null branch, pseudo branch entry, log from HEAD",
    server: true,
    prepare: prepareDetached,
    observe: observeDetached,
  },
  {
    name: "root-and-merge",
    description: "root commit diffBase null, add/modify/delete file list, merge commit diffBase = first parent",
    server: true,
    prepare: prepareRootAndMerge,
    observe: observeRootAndMerge,
  },
  {
    name: "remotes",
    description: "local/remote branch listing, checkout of local, tracking and orphaned remote branches",
    server: true,
    prepare: prepareRemotes,
    observe: observeRemotes,
  },
  {
    name: "history-paging",
    description: "100-commit log page, skip clamping, branch selection and log search pagination",
    server: true,
    prepare: preparePaging,
    observe: observePaging,
  },
];
