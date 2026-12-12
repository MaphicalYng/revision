/**
 * Git plumbing helpers for golden fixtures.
 *
 * Every invocation uses an argument array (never a shell string) and inherits
 * the sandbox environment installed by `createSandbox`, so fixtures stay
 * isolated and reproducible.
 */

import { execFile, spawn } from "node:child_process";
import { mkdir, readFile, rm, writeFile } from "node:fs/promises";
import path from "node:path";
import { promisify } from "node:util";

const execFileAsync = promisify(execFile);

/**
 * Run git inside `repo`, returning trimmed stdout.
 * `date` overrides the commit timestamp for this invocation only.
 */
export async function git(repo, args, { date, allowFailure = false, encoding = "utf8" } = {}) {
  const env = { ...process.env };
  if (date) {
    env.GIT_AUTHOR_DATE = date;
    env.GIT_COMMITTER_DATE = date;
  }
  try {
    const { stdout } = await execFileAsync("git", ["-C", repo, ...args], {
      env,
      encoding,
      maxBuffer: 64 * 1024 * 1024,
    });
    return stdout;
  } catch (error) {
    if (allowFailure) {
      return { failed: true, code: error.code ?? -1, stderr: String(error.stderr ?? error.message) };
    }
    const stderr = String(error.stderr ?? "").trim();
    throw Object.assign(new Error(`git ${args.join(" ")} failed in ${repo}: ${stderr || error.message}`), {
      cause: error,
    });
  }
}

/**
 * Run git with a stdin payload (fast-import). `execFile` has no async `input`
 * option, so this uses `spawn` and closes stdin explicitly — otherwise git
 * waits for EOF forever.
 */
export async function gitInput(repo, args, input) {
  return new Promise((resolve, reject) => {
    const child = spawn("git", ["-C", repo, ...args], { env: { ...process.env } });
    let stdout = "";
    let stderr = "";
    child.stdout.setEncoding("utf8");
    child.stderr.setEncoding("utf8");
    child.stdout.on("data", (chunk) => {
      stdout += chunk;
    });
    child.stderr.on("data", (chunk) => {
      stderr += chunk;
    });
    child.on("error", reject);
    child.on("close", (code) => {
      if (code === 0) resolve(stdout);
      else reject(new Error(`git ${args.join(" ")} failed (${code}): ${stderr.trim()}`));
    });
    child.stdin.end(input);
  });
}

/** Run git and capture stdout+stderr as raw buffers (for invalid-UTF-8 fixtures). */
export async function gitRaw(repo, args, { date } = {}) {
  const env = { ...process.env };
  if (date) {
    env.GIT_AUTHOR_DATE = date;
    env.GIT_COMMITTER_DATE = date;
  }
  return execFileAsync("git", ["-C", repo, ...args], { env, encoding: "buffer", maxBuffer: 64 * 1024 * 1024 });
}

/** `git init` with the branch name pinned regardless of user configuration. */
export async function initRepo(ctx, relativePath, { bare = false, branch = "main" } = {}) {
  const dir = ctx.path(relativePath);
  await mkdir(dir, { recursive: true });
  const args = ["init", "--quiet", `--initial-branch=${branch}`];
  if (bare) args.push("--bare");
  await git(dir, args);
  return dir;
}

export async function writeFileAt(ctx, repo, relativePath, content) {
  const full = path.join(repo, relativePath);
  await mkdir(path.dirname(full), { recursive: true });
  await writeFile(full, content);
  return full;
}

export async function readFileAt(repo, relativePath) {
  return readFile(path.join(repo, relativePath), "utf8");
}

export async function removeAt(repo, relativePath) {
  await rm(path.join(repo, relativePath), { recursive: true, force: true });
}

export async function stage(repo, ...paths) {
  await git(repo, ["add", "--", ...paths]);
}

/** Commit whatever is staged (or `--allow-empty`), with a deterministic date. */
export async function commit(repo, message, { date, allowEmpty = false, args = [] } = {}) {
  const full = ["commit", "--quiet", "-m", message, ...args];
  if (allowEmpty) full.push("--allow-empty");
  await git(repo, full, { date });
  return (await git(repo, ["rev-parse", "HEAD"])).trim();
}

/** Write a file, stage it and commit it in one step. */
export async function commitFile(ctx, repo, relativePath, content, message, { date } = {}) {
  await writeFileAt(ctx, repo, relativePath, content);
  await stage(repo, relativePath);
  return commit(repo, message, { date });
}

/** Stage every change and commit it. */
export async function commitAll(ctx, repo, message, { date, allowEmpty = false } = {}) {
  await git(repo, ["add", "-A"]);
  return commit(repo, message, { date, allowEmpty });
}

/**
 * Git calls made by the code under test inherit `process.env`; fixtures must
 * use the exact same environment so object IDs line up.
 */
export function fixtureEnv() {
  return { ...process.env };
}

export async function headSha(repo) {
  const result = await git(repo, ["rev-parse", "--verify", "--quiet", "HEAD"], { allowFailure: true });
  return typeof result === "string" ? result.trim() : null;
}

/** Repository-level state captured before/after a write operation. */
export async function repoState(repo) {
  const head = await git(repo, ["rev-parse", "--verify", "--quiet", "HEAD"], { allowFailure: true });
  const status = await git(repo, ["status", "--porcelain=v1", "-z", "-M", "--untracked-files=all"]);
  const staged = await git(repo, ["diff", "--cached", "--name-status", "-z", "-M"]);
  const refs = await git(repo, ["for-each-ref", "--format=%(refname) %(objectname)"]);
  const files = await git(repo, ["ls-tree", "-r", "-z", "--name-only", "HEAD"], { allowFailure: true });
  return {
    hasHead: !head.failed,
    head: head.failed ? null : head.trim(),
    status: status.split("\0").filter(Boolean),
    staged: staged.split("\0").filter(Boolean),
    refs: refs.split("\n").filter(Boolean).sort(),
    trackedFiles: typeof files === "string" ? files.split("\0").filter(Boolean) : [],
  };
}
