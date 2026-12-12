/**
 * Branch transitions: dirty-worktree checkout blocking, clean checkout, and the
 * three pull paths (checked-out branch, other local branch, broken upstream).
 *
 * Each variant gets its own repository so the blocking condition is
 * independent, and every attempt records repository state afterwards — a
 * blocked checkout must not move HEAD or the index.
 */

import { unlink } from "node:fs/promises";

import { commit, commitFile, git, initRepo, stage, writeFileAt } from "../lib/git.mjs";
import { apiObservation, moduleObservation, stateObservation } from "../lib/observe.mjs";

/** main + a divergent `other` branch carrying `other.txt`. */
async function seedBranchPair(ctx, relativePath) {
  const repo = await initRepo(ctx, relativePath);
  await writeFileAt(ctx, repo, "tracked.txt", "tracked\n");
  await writeFileAt(ctx, repo, "rename-me.txt", "rename me\n");
  await stage(repo, "tracked.txt", "rename-me.txt");
  const mainCommit = await commit(repo, "Base", { date: ctx.nextDate() });
  await git(repo, ["checkout", "--quiet", "-b", "other"]);
  const otherCommit = await commitFile(ctx, repo, "other.txt", "other branch\n", "Other branch", {
    date: ctx.nextDate(),
  });
  await git(repo, ["checkout", "--quiet", "main"]);
  return { repo, mainCommit, otherCommit };
}

const DIRTY_VARIANTS = {
  "v-unstaged": async (ctx, repo) => {
    await writeFileAt(ctx, repo, "tracked.txt", "tracked\nunstaged\n");
  },
  "v-staged": async (ctx, repo) => {
    await writeFileAt(ctx, repo, "tracked.txt", "tracked\nstaged\n");
    await stage(repo, "tracked.txt");
  },
  "v-untracked": async (ctx, repo) => {
    await writeFileAt(ctx, repo, "untracked.txt", "untracked\n");
  },
  "v-rename": async (ctx, repo) => {
    await git(repo, ["mv", "rename-me.txt", "renamed-me.txt"]);
  },
  "v-staged-delete": async (ctx, repo) => {
    await git(repo, ["rm", "--quiet", "rename-me.txt"]);
  },
  "v-unstaged-delete": async (ctx, repo) => {
    // Delete from the working tree only: the index still tracks the file.
    await unlink(`${repo}/rename-me.txt`);
  },
  "v-clean": async () => {},
};

async function prepareCheckout(ctx) {
  const root = await ctx.mkdir("checkout/fixture-root");
  const fixtures = { root, variants: {} };
  for (const [name, mutate] of Object.entries(DIRTY_VARIANTS)) {
    const seeded = await seedBranchPair(ctx, `checkout/fixture-root/${name}`);
    await mutate(ctx, seeded.repo);
    fixtures.variants[name] = { repo: seeded.repo, mainCommit: seeded.mainCommit, otherCommit: seeded.otherCommit };
  }
  return { root, fixtures };
}

async function observeCheckout(ctx, fixture, server) {
  const observations = [];
  for (const name of Object.keys(DIRTY_VARIANTS)) {
    const base = `/api/repo/${encodeURIComponent(name)}`;
    observations.push(await stateObservation(`${name}:state-before`, fixture.variants[name].repo));
    observations.push(
      await apiObservation(server.url, `${name}:checkout`, { method: "POST", path: `${base}/checkout?branch=other` }),
    );
    observations.push(await stateObservation(`${name}:state-after`, fixture.variants[name].repo));
    observations.push(await apiObservation(server.url, `${name}:work`, { path: `${base}/work` }));
  }
  observations.push(
    await apiObservation(server.url, "checkout:invalid-empty", { method: "POST", path: "/api/repo/v-clean/checkout?branch=" }),
  );
  observations.push(
    await apiObservation(server.url, "checkout:invalid-too-long", {
      method: "POST",
      path: `/api/repo/v-clean/checkout?branch=${"b".repeat(301)}`,
    }),
  );
  return observations;
}

// ---------------------------------------------------------------- pull ---

async function seedOrigin(ctx, name) {
  const origin = await initRepo(ctx, `pull/fixture-root/${name}.git`, { bare: true });
  const seed = await initRepo(ctx, `pull/fixture-root/${name}-seed`);
  const firstCommit = await commitFile(ctx, seed, "f.txt", "seed\n", "Seed", { date: ctx.nextDate() });
  await git(seed, ["remote", "add", "origin", origin]);
  await git(seed, ["push", "--quiet", "-u", "origin", "main"]);
  return { origin, seed, firstCommit };
}

async function cloneFrom(ctx, origin, name) {
  const dir = ctx.path("pull/fixture-root", name);
  await git(ctx.base, ["clone", "--quiet", origin, dir]);
  return dir;
}

async function preparePull(ctx) {
  const root = await ctx.mkdir("pull/fixture-root");
  const fixtures = {
    root,
    note: "a branch whose configured remote was deleted and a branch with no upstream both resolve to the same \"no upstream configured for branch: solo\" error — pull cannot tell the two apart",
  };

  // 1. Checked-out branch with a fast-forwardable upstream.
  const current = await seedOrigin(ctx, "current");
  const currentLocal = await cloneFrom(ctx, current.origin, "current");
  const currentUpstream = await commitFile(ctx, current.seed, "f.txt", "seed\nupstream\n", "Upstream commit", {
    date: ctx.nextDate(),
  });
  await git(current.seed, ["push", "--quiet", "origin", "main"]);
  fixtures.current = { repo: currentLocal, upstreamCommit: currentUpstream, origin: current.origin };

  // 2. Non-checked-out local branch with an upstream that moved forward.
  const other = await seedOrigin(ctx, "other");
  await git(other.seed, ["push", "--quiet", "origin", "main:refs/heads/feature"]);
  await git(other.seed, ["fetch", "--quiet", "origin"]);
  const otherLocal = await cloneFrom(ctx, other.origin, "other");
  await git(otherLocal, ["branch", "--quiet", "--track", "feature", "origin/feature"]);
  await git(other.seed, ["checkout", "--quiet", "-b", "feature", "--track", "origin/feature"]);
  const otherUpstream = await commitFile(ctx, other.seed, "feature.txt", "feature upstream\n", "Feature upstream", {
    date: ctx.nextDate(),
  });
  await git(other.seed, ["push", "--quiet", "origin", "feature"]);
  fixtures.other = { repo: otherLocal, upstreamCommit: otherUpstream };

  // 3. Local branch whose upstream diverged: fetch must reject a non-ff update.
  const diverged = await seedOrigin(ctx, "non-ff");
  await git(diverged.seed, ["push", "--quiet", "origin", "main:refs/heads/feature"]);
  await git(diverged.seed, ["fetch", "--quiet", "origin"]);
  const divergedLocal = await cloneFrom(ctx, diverged.origin, "non-ff");
  await git(divergedLocal, ["branch", "--quiet", "--track", "feature", "origin/feature"]);
  await git(divergedLocal, ["checkout", "--quiet", "feature"]);
  const localDivergence = await commitFile(ctx, divergedLocal, "local.txt", "local\n", "Local divergence", {
    date: ctx.nextDate(),
  });
  await git(divergedLocal, ["checkout", "--quiet", "main"]);
  await git(diverged.seed, ["checkout", "--quiet", "-b", "feature", "--track", "origin/feature"]);
  await commitFile(ctx, diverged.seed, "rewritten.txt", "rewritten\n", "Upstream rewrite", { date: ctx.nextDate() });
  await git(diverged.seed, ["push", "--quiet", "--force", "origin", "feature"]);
  fixtures.nonFf = { repo: divergedLocal, localCommit: localDivergence };

  // 4. Branch whose configured remote was deleted.
  const orphan = await seedOrigin(ctx, "missing-remote");
  const orphanLocal = await cloneFrom(ctx, orphan.origin, "missing-remote");
  await git(orphanLocal, ["branch", "--quiet", "--track", "solo", "origin/main"]);
  await git(orphanLocal, ["remote", "remove", "origin"]);
  fixtures.missingRemote = { repo: orphanLocal };

  // 5. Branch with no upstream at all.
  const noUpstream = await seedOrigin(ctx, "no-upstream");
  const noUpstreamLocal = await cloneFrom(ctx, noUpstream.origin, "no-upstream");
  await git(noUpstreamLocal, ["branch", "--quiet", "solo"]);
  fixtures.noUpstream = { repo: noUpstreamLocal };

  return { root, fixtures };
}

async function observePull(ctx, fixture, server, backend) {
  const observations = [];
  const at = (id) => `/api/repo/${encodeURIComponent(id)}`;

  observations.push(await stateObservation("pull:current-before", fixture.current.repo));
  observations.push(
    await apiObservation(server.url, "pull:current", { method: "POST", path: `${at("current")}/pull?branch=main` }),
  );
  observations.push(await stateObservation("pull:current-after", fixture.current.repo));

  observations.push(await stateObservation("pull:other-before", fixture.other.repo));
  observations.push(
    await apiObservation(server.url, "pull:other", { method: "POST", path: `${at("other")}/pull?branch=feature` }),
  );
  observations.push(await stateObservation("pull:other-after", fixture.other.repo));

  observations.push(await stateObservation("pull:non-ff-before", fixture.nonFf.repo));
  observations.push(
    await apiObservation(server.url, "pull:non-ff", { method: "POST", path: `${at("non-ff")}/pull?branch=feature` }),
  );
  observations.push(await stateObservation("pull:non-ff-after", fixture.nonFf.repo));

  observations.push(
    await apiObservation(server.url, "pull:missing-remote", {
      method: "POST",
      path: `${at("missing-remote")}/pull?branch=solo`,
    }),
  );
  observations.push(
    await apiObservation(server.url, "pull:no-upstream", {
      method: "POST",
      path: `${at("no-upstream")}/pull?branch=solo`,
    }),
  );
  observations.push(
    await apiObservation(server.url, "pull:unknown-branch", { method: "POST", path: `${at("current")}/pull?branch=nope` }),
  );
  observations.push(
    await apiObservation(server.url, "pull:invalid-empty", { method: "POST", path: `${at("current")}/pull?branch=` }),
  );

  observations.push(
    moduleObservation("pull:remote-url", "remoteUrl(repo)", await backend.remoteUrl(fixture.current.repo)),
  );

  return observations;
}

export const transitionScenarios = [
  {
    name: "checkout-dirty",
    description: "every dirty working-tree shape blocks checkout with 409 and leaves HEAD alone; clean checkout succeeds",
    server: true,
    prepare: prepareCheckout,
    observe: observeCheckout,
  },
  {
    name: "pull",
    description: "fast-forward pull on the current branch, ref-only update for another branch, non-ff and broken upstream errors",
    server: true,
    prepare: preparePull,
    observe: observePull,
  },
];
