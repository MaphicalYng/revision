import test, { after, before } from "node:test";
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import http from "node:http";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

/**
 * Black-box HTTP tests against the real native binary.
 *
 * Nothing here imports the Rust crates: the server is spawned exactly as the
 * desktop shell spawns it (`revision-internal serve --root … --port 0`), and
 * every assertion goes over a real socket.
 */

const ROOT = path.resolve(fileURLToPath(new URL("..", import.meta.url)));
const EMBEDDED_PAGE = path.join(ROOT, "crates/revision-api/assets/page.html.inc");

/**
 * Build the debug binaries once per test process.
 *
 * `cargo` is always asked instead of inferring freshness from the binary
 * existing in `target/debug`: `revision-api` embeds
 * `crates/revision-api/assets/page.html.inc` with `include_str!`, so a binary
 * built before the last page build keeps serving the previous document while
 * this suite compares against the freshly regenerated asset. `npm test` builds
 * both artefacts through `pretest`; invoking `cargo` here as well keeps a
 * direct `node --test tests/api.test.mjs` run honest, and costs nothing when
 * the fingerprint is current (~0.1s no-op). Cargo itself decides what has to
 * recompile, so this cannot produce a stale or half-built binary.
 */
let nativeBuildDone = false;

function ensureNativeBinary() {
  if (nativeBuildDone) return;
  execFileSync("cargo", ["build", "-p", "revision-cli", "--bins"], {
    cwd: ROOT,
    stdio: ["ignore", "inherit", "inherit"],
  });
  nativeBuildDone = true;
}

function nativeBinary(name = "revision") {
  const override = process.env.REVISION_NATIVE_BIN;
  if (override) {
    return name === "revision" ? override : path.join(path.dirname(override), name);
  }
  ensureNativeBinary();
  return path.join(ROOT, "target", "debug", name);
}

function git(cwd, args) {
  execFileSync("git", args, {
    cwd,
    encoding: "utf8",
    env: { ...process.env, GIT_CONFIG_NOSYSTEM: "1", GIT_CONFIG_GLOBAL: "/dev/null" },
  });
}

/** Sandbox root with one repo: tracked file modified, plus staged/untracked files. */
function createSandbox() {
  const sandbox = mkdtempSync(path.join(tmpdir(), "revision-api-test-"));
  const repo = path.join(sandbox, "repo");
  execFileSync("mkdir", ["-p", repo]);
  git(sandbox, ["init", "-q", "repo"]);
  git(repo, ["config", "user.name", "API Test"]);
  git(repo, ["config", "user.email", "api@example.com"]);
  writeFileSync(path.join(repo, "tracked.txt"), "one\n");
  git(repo, ["add", "tracked.txt"]);
  git(repo, ["commit", "-qm", "first commit"]);

  git(repo, ["branch", "other"]);

  writeFileSync(path.join(repo, "tracked.txt"), "two\n");
  writeFileSync(path.join(repo, "untracked.txt"), "hello untracked\n");
  writeFileSync(path.join(repo, "added.txt"), "newly added\n");
  git(repo, ["add", "added.txt"]);
  return { sandbox, repo };
}

function startServer(root, { quiet = true, cwd = tmpdir(), host = "127.0.0.1" } = {}) {
  const child = spawn(
    nativeBinary("revision-internal"),
    [
      "serve",
      "--root",
      root,
      "--port",
      "0",
      "--host",
      host,
      ...(quiet ? ["--quiet"] : []),
    ],
    { cwd, stdio: ["ignore", "pipe", "pipe"] },
  );
  return new Promise((resolve, reject) => {
    let stdout = "";
    let stderr = "";
    const timer = setTimeout(() => {
      child.kill("SIGKILL");
      reject(new Error(`handshake timeout. stdout=${stdout} stderr=${stderr}`));
    }, 30_000);
    child.stdout.setEncoding("utf8");
    child.stderr.setEncoding("utf8");
    child.stdout.on("data", (chunk) => {
      stdout += chunk;
      const token = /NODE_LISTENING=(\S+)/.exec(stdout);
      const port = /NODE_PORT=(\d+)/.exec(stdout);
      if (!token || !port) return;
      clearTimeout(timer);
      resolve({
        child,
        token: token[1],
        port: Number(port[1]),
        url: `http://127.0.0.1:${port[1]}`,
        stdout: () => stdout,
        stderr: () => stderr,
      });
    });
    child.stderr.on("data", (chunk) => {
      stderr += chunk;
    });
    child.on("exit", (code) => {
      clearTimeout(timer);
      reject(new Error(`server exited with ${code}. stderr=${stderr}`));
    });
  });
}

function stop(server) {
  return new Promise((resolve) => {
    if (!server || server.child.exitCode !== null) {
      resolve();
      return;
    }
    const timer = setTimeout(() => {
      server.child.kill("SIGKILL");
    }, 10_000);
    server.child.once("exit", () => {
      clearTimeout(timer);
      resolve();
    });
    server.child.kill("SIGTERM");
  });
}

/** Raw request helper: full control over headers, no redirects, no forbidden-header stripping. */
function request(server, requestPath, { method = "GET", token, headers = {}, body } = {}) {
  const merged = { ...headers };
  if (token) merged.authorization = `Bearer ${token}`;
  if (body !== undefined) merged["content-length"] = Buffer.byteLength(body);
  return new Promise((resolve, reject) => {
    const req = http.request(
      { host: "127.0.0.1", port: server.port, path: requestPath, method, headers: merged },
      (res) => {
        const chunks = [];
        res.on("data", (chunk) => chunks.push(chunk));
        res.on("end", () =>
          resolve({
            status: res.statusCode,
            headers: res.headers,
            body: Buffer.concat(chunks),
          }),
        );
      },
    );
    req.on("error", reject);
    if (body !== undefined) req.write(body);
    req.end();
  });
}

function json(response) {
  return JSON.parse(response.body.toString("utf8"));
}

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

let sandbox;
let server;

before(async () => {
  ({ sandbox } = createSandbox());
  // Spawn from a directory that has no `src/` or `dist/`: serving the page
  // proves the document is embedded in the binary, not read at runtime.
  server = await startServer(sandbox, { quiet: true, cwd: tmpdir() });
});

after(async () => {
  await stop(server);
  if (sandbox) rmSync(sandbox, { recursive: true, force: true });
});

test("static shell is public, embedded and byte-identical to the build asset", async () => {
  const response = await request(server, "/");
  assert.equal(response.status, 200);
  assert.equal(response.headers["content-type"], "text/html; charset=utf-8");
  const expected = readFileSync(EMBEDDED_PAGE, "utf8");
  assert.equal(response.body.toString("utf8"), expected);
  assert.ok(response.body.length > 100_000, "page should carry its inline assets");
  assert.match(response.body.toString("utf8"), /^<!DOCTYPE html>/);

  const index = await request(server, "/index.html");
  assert.equal(index.status, 200);
  assert.deepEqual(index.body, response.body);
});

test("static compatibility assets are served without a token and unknown paths are 404", async () => {
  const css = await request(server, "/style.css");
  assert.equal(css.status, 200);
  assert.equal(css.headers["content-type"], "text/css; charset=utf-8");
  assert.match(css.body.toString("utf8"), /--bg:/);

  const js = await request(server, "/app.js");
  assert.equal(js.status, 200);
  assert.equal(js.headers["content-type"], "application/javascript; charset=utf-8");
  assert.ok(js.body.length > 10_000);

  const icon = await request(server, "/favicon.ico");
  assert.equal(icon.status, 200);
  assert.equal(icon.headers["content-type"], "image/png");
  assert.deepEqual(icon.body.subarray(0, 8), Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]));

  const svg = await request(server, "/favicon.svg");
  assert.equal(svg.status, 200);
  assert.match(svg.body.toString("utf8"), /^<svg/);

  for (const unknown of ["/welcome", "/package.json", "/app.jsx", "/index.htm"]) {
    const response = await request(server, unknown);
    assert.equal(response.status, 404, `${unknown} should 404`);
    assert.equal(json(response).error, "not found");
  }

  const post = await request(server, "/", { method: "POST" });
  assert.equal(post.status, 404);
});

test("every response carries the security header set", async () => {
  for (const target of ["/", "/api/health", "/missing"]) {
    const response = await request(server, target, { token: server.token });
    assert.equal(response.headers["x-content-type-options"], "nosniff");
    assert.equal(response.headers["x-frame-options"], "DENY");
    assert.equal(response.headers["referrer-policy"], "no-referrer");
    assert.equal(response.headers["cache-control"], "no-store");
    assert.match(response.headers["content-security-policy"], /default-src 'self'/);
  }
});

test("token model: API requires it, Bearer wins over the query token", async () => {
  const anonymous = await request(server, "/api/health");
  assert.equal(anonymous.status, 401);
  assert.equal(anonymous.headers["www-authenticate"], "Bearer");
  assert.match(json(anonymous).error, /^unauthorized: pass the token via \?token= or Authorization: Bearer$/);

  const wrong = await request(server, "/api/health", { token: "<invalid-test-token>" });
  assert.equal(wrong.status, 401);

  const query = await request(server, `/api/health?token=${encodeURIComponent(server.token)}`);
  assert.equal(query.status, 200);
  assert.deepEqual(json(query), { ok: true });

  const bearer = await request(server, "/api/health", { token: server.token });
  assert.equal(bearer.status, 200);

  // A present Bearer header takes priority over a valid query token.
  const precedence = await request(
    server,
    `/api/health?token=${encodeURIComponent(server.token)}`,
    { headers: { authorization: "Bearer <invalid-test-token>" } },
  );
  assert.equal(precedence.status, 401);

  // Non-Bearer authorization falls through to the query token.
  const basic = await request(server, `/api/health?token=${encodeURIComponent(server.token)}`, {
    headers: { authorization: "Basic abc" },
  });
  assert.equal(basic.status, 200);
});

test("origin: only the listener's own origins pass; rebinding and null are refused", async () => {
  const samePort = `http://127.0.0.1:${server.port}`;

  // No Origin at all: a direct HTTP client (the CLI's own handshake, curl).
  const noOrigin = await request(server, "/api/health", { token: server.token });
  assert.equal(noOrigin.status, 200);

  const sameOrigin = await request(server, "/api/health", {
    token: server.token,
    headers: { origin: samePort, host: `127.0.0.1:${server.port}` },
  });
  assert.equal(sameOrigin.status, 200, "the real page origin is same-origin");

  const localhostAlias = await request(server, "/api/health", {
    token: server.token,
    headers: { origin: `http://localhost:${server.port}` },
  });
  assert.equal(localhostAlias.status, 200, "localhost is a loopback alias for the same port");

  // DNS rebinding: the attacker's origin and Host header are BOTH the evil
  // domain, and the socket is loopback. Origin == Host must not certify it.
  const rebinding = await request(server, "/api/repo/repo/pull", {
    method: "POST",
    token: server.token,
    headers: { origin: `http://evil.example:${server.port}`, host: `evil.example:${server.port}` },
  });
  assert.equal(rebinding.status, 403, "Origin == Host on a domain is a rebinding attempt");
  assert.equal(json(rebinding).error, "forbidden origin");

  // A different local service on a different port is a different origin.
  const crossPort = await request(server, "/api/health", {
    token: server.token,
    headers: { origin: "http://127.0.0.1:9" },
  });
  assert.equal(crossPort.status, 403, "loopback on another port must not be whitelisted");

  // Sandboxed iframe / data: document. Applies to writes too.
  const nullWrite = await request(server, "/api/repo/repo/checkout", {
    method: "POST",
    token: server.token,
    headers: { origin: "null" },
  });
  assert.equal(nullWrite.status, 403, "Origin: null is never same-origin over HTTP");

  const nullRead = await request(server, "/api/health", {
    token: server.token,
    headers: { origin: "null" },
  });
  assert.equal(nullRead.status, 403);
});

test("origin: a wildcard bind accepts IP literals on the real port and nothing else", async () => {
  const wildcard = await startServer(sandbox, { quiet: true, cwd: tmpdir(), host: "0.0.0.0" });
  try {
    const port = wildcard.port;
    const lanIp = `http://192.0.2.5:${port}`;

    const lan = await request(wildcard, "/api/health", {
      token: wildcard.token,
      headers: { origin: lanIp, host: `192.0.2.5:${port}` },
    });
    assert.equal(lan.status, 200, "a LAN IP literal on the bound port is same-origin");

    const loopback = await request(wildcard, "/api/health", {
      token: wildcard.token,
      headers: { origin: `http://127.0.0.1:${port}` },
    });
    assert.equal(loopback.status, 200);

    // Same request shape, domain instead of IP literal: still a rebinding
    // attempt, so the wildcard rule must not admit it.
    const domain = await request(wildcard, "/api/health", {
      token: wildcard.token,
      headers: { origin: `http://evil.example:${port}`, host: `evil.example:${port}` },
    });
    assert.equal(domain.status, 403);

    const wrongPort = await request(wildcard, "/api/health", {
      token: wildcard.token,
      headers: { origin: "http://192.0.2.5:9", host: `192.0.2.5:${port}` },
    });
    assert.equal(wrongPort.status, 403);

    // The page is reachable through loopback even though the socket is wildcard.
    const page = await request(wildcard, "/");
    assert.equal(page.status, 200);
  } finally {
    await stop(wildcard);
  }
});

test("repos are discovered with fresh metadata", async () => {
  const response = await request(server, "/api/repos", { token: server.token });
  assert.equal(response.status, 200);
  const body = json(response);
  assert.equal(body.repos.length, 1);
  const [repo] = body.repos;
  assert.equal(repo.id, "repo");
  assert.equal(repo.name, "repo");
  assert.ok(repo.path.endsWith(`${path.sep}repo`));
  assert.equal(typeof repo.branch, "string");
  assert.equal(repo.lastCommit.subject, "first commit");
  assert.match(repo.lastCommit.sha, /^[0-9a-f]{40}$/);

  const missing = await request(server, "/api/repo/nope/work", { token: server.token });
  assert.equal(missing.status, 404);
  assert.match(json(missing).error, /^unknown repo: nope$/);

  const malformed = await request(server, "/api/repo/%zz/work", { token: server.token });
  assert.equal(malformed.status, 500);
  assert.equal(json(malformed).error, "URI malformed");
});

test("branches, log paging and commit reads keep the reference contract", async () => {
  const branches = await request(server, "/api/repo/repo/branches", { token: server.token });
  assert.equal(branches.status, 200);
  assert.ok(Array.isArray(json(branches).branches));
  assert.ok(json(branches).branches.some((branch) => branch.current));

  const log = await request(server, "/api/repo/repo/log", { token: server.token });
  assert.equal(log.status, 200);
  const page = json(log);
  assert.equal(page.commits.length, 1);
  assert.equal(page.hasMore, false);
  const sha = page.commits[0].sha;

  const search = await request(
    server,
    "/api/repo/repo/log?branch=HEAD&skip=-3&q=FIRST",
    { token: server.token },
  );
  assert.equal(search.status, 200);
  assert.equal(json(search).commits.length, 1);

  const commit = await request(server, `/api/repo/repo/commit/${sha}`, { token: server.token });
  assert.equal(commit.status, 200);
  const detail = json(commit);
  assert.equal(detail.sha, sha);
  assert.ok(detail.files.some((file) => file.path === "tracked.txt"));

  const diff = await request(server, `/api/repo/repo/commit/${sha}/diff?file=tracked.txt`, {
    token: server.token,
  });
  assert.equal(diff.status, 200);
  assert.equal(json(diff).file, "tracked.txt");
  assert.ok(Array.isArray(json(diff).hunks));

  const file = await request(server, `/api/repo/repo/commit/${sha}/file?file=tracked.txt`, {
    token: server.token,
  });
  assert.equal(file.status, 200);
  assert.equal(json(file).new, "one\n");

  const notInCommit = await request(
    server,
    `/api/repo/repo/commit/${sha}/diff?file=missing.txt`,
    { token: server.token },
  );
  assert.equal(notInCommit.status, 404);
  assert.match(json(notInCommit).error, /^file not in commit: missing\.txt$/);

  const shortSha = await request(server, "/api/repo/repo/commit/abc", { token: server.token });
  assert.equal(shortSha.status, 400);
  assert.match(json(shortSha).error, /^invalid revision: abc$/);

  const nonHex = await request(server, "/api/repo/repo/commit/zzz", { token: server.token });
  assert.equal(nonHex.status, 404);
  assert.equal(json(nonHex).error, "not found");
});

test("validation errors reuse core messages", async () => {
  const longBranch = "a".repeat(301);
  const branch = await request(
    server,
    `/api/repo/repo/log?branch=${"a".repeat(300)}`,
    { token: server.token },
  );
  assert.notEqual(branch.status, 400, "300 characters passes validation");
  assert.equal(branch.status, 502, "git rejects the unknown branch");
  assert.match(json(branch).error, /^git: /);

  const tooLong = await request(server, `/api/repo/repo/log?branch=${longBranch}`, {
    token: server.token,
  });
  assert.equal(tooLong.status, 400);
  assert.equal(json(tooLong).error, "invalid branch");

  const query = await request(server, `/api/repo/repo/log?q=${"a".repeat(301)}`, {
    token: server.token,
  });
  assert.equal(query.status, 400);
  assert.equal(json(query).error, "invalid search query");

  for (const candidate of ["/etc/passwd", "..%2Fescape", "", "a%00b"]) {
    const response = await request(
      server,
      `/api/repo/repo/work/diff?file=${candidate}`,
      { token: server.token },
    );
    assert.equal(response.status, 400, `file=${candidate}`);
    assert.equal(json(response).error, "invalid file path");
  }

  const missingFile = await request(
    server,
    "/api/repo/repo/work/diff?file=not-changed.txt",
    { token: server.token },
  );
  assert.equal(missingFile.status, 404);
  assert.match(json(missingFile).error, /^file not among working tree changes: not-changed\.txt$/);

  const emptyBranch = await request(server, "/api/repo/repo/checkout?branch=", {
    method: "POST",
    token: server.token,
  });
  assert.equal(emptyBranch.status, 400);
  assert.equal(json(emptyBranch).error, "invalid branch");

  const notABranch = await request(server, "/api/repo/repo/checkout?branch=nope", {
    method: "POST",
    token: server.token,
  });
  assert.equal(notABranch.status, 502);
  assert.match(json(notABranch).error, /^git: not a branch: nope$/);
});

test("checkout maps a dirty worktree to 409 and the current branch to 200", async () => {
  const dirty = await request(server, "/api/repo/repo/checkout?branch=other", {
    method: "POST",
    token: server.token,
  });
  assert.equal(dirty.status, 409);
  assert.equal(
    json(dirty).error,
    "Checkout blocked: commit, stash, or remove all tracked and untracked changes first",
  );

  const branches = json(
    await request(server, "/api/repo/repo/branches", { token: server.token }),
  ).branches;
  const current = branches.find((branch) => branch.current).name;
  const same = await request(
    server,
    `/api/repo/repo/checkout?branch=${encodeURIComponent(current)}`,
    { method: "POST", token: server.token },
  );
  assert.equal(same.status, 200);
  assert.deepEqual(json(same), { ok: true, branch: current, created: false });
});

test("pull without a remote fails as a git error, not a validation error", async () => {
  const branches = json(
    await request(server, "/api/repo/repo/branches", { token: server.token }),
  ).branches;
  const current = branches.find((branch) => branch.current).name;

  const empty = await request(server, "/api/repo/repo/pull?branch=", {
    method: "POST",
    token: server.token,
  });
  assert.equal(empty.status, 400);
  assert.equal(json(empty).error, "invalid branch");

  const noRemote = await request(
    server,
    `/api/repo/repo/pull?branch=${encodeURIComponent(current)}`,
    { method: "POST", token: server.token },
  );
  assert.equal(noRemote.status, 502);
  assert.match(json(noRemote).error, /^git: /);
});

test("work status, diff and file expose the working tree", async () => {
  const status = await request(server, "/api/repo/repo/work", { token: server.token });
  assert.equal(status.status, 200);
  const work = json(status);
  assert.equal(work.hasHead, true);
  const paths = work.files.map((file) => file.path).sort();
  assert.deepEqual(paths, ["added.txt", "tracked.txt", "untracked.txt"]);
  const untracked = work.files.find((file) => file.path === "untracked.txt");
  assert.equal(untracked.untracked, true);
  assert.equal(untracked.code, "??");

  const diff = await request(server, "/api/repo/repo/work/diff?file=untracked.txt", {
    token: server.token,
  });
  assert.equal(diff.status, 200);
  const diffBody = json(diff);
  assert.equal(diffBody.file, "untracked.txt");
  assert.ok(diffBody.hunks.length > 0);
  assert.ok(diffBody.counts.additions > 0);

  const file = await request(server, "/api/repo/repo/work/file?file=untracked.txt", {
    token: server.token,
  });
  assert.equal(file.status, 200);
  assert.equal(json(file).old, null);
  assert.equal(json(file).new, null, "untracked content comes from work/diff, like the reference");
});

test("localnet reports a verdict and web mode cannot open Settings", async () => {
  const response = await request(server, "/api/localnet?repo=repo", { token: server.token });
  assert.equal(response.status, 200);
  const body = json(response);
  assert.ok(["granted", "blocked", "unknown"].includes(body.status));
  assert.equal(body.canOpenSettings, false);

  const settings = await request(server, "/api/localnet/open-settings", {
    method: "POST",
    token: server.token,
  });
  assert.equal(settings.status, 404);
  assert.equal(json(settings).error, "not available in web mode");
});

test("commit body limits and JSON validation happen before core", async () => {
  const commit = (body) =>
    request(server, "/api/repo/repo/work/commit", {
      method: "POST",
      token: server.token,
      headers: { "content-type": "application/json" },
      body,
    });

  const oversized = await commit(JSON.stringify({ message: "x".repeat(70 * 1024) }));
  assert.equal(oversized.status, 413);
  assert.equal(json(oversized).error, "JSON body too large");

  // Exactly 64 KiB is accepted by the limit and fails JSON parsing instead.
  const boundary = await commit(" ".repeat(64 * 1024));
  assert.equal(boundary.status, 400);
  assert.equal(json(boundary).error, "invalid JSON body");

  const invalid = await commit("{not json");
  assert.equal(invalid.status, 400);
  assert.equal(json(invalid).error, "invalid JSON body");

  const arrayBody = await commit("[]");
  assert.equal(arrayBody.status, 400);
  assert.equal(json(arrayBody).error, "invalid JSON body");

  const wrongType = await commit(JSON.stringify({ message: 42 }));
  assert.equal(wrongType.status, 400);
  assert.equal(json(wrongType).error, "invalid commit message");

  const tooLong = await commit(JSON.stringify({ message: "x".repeat(10_001) }));
  assert.equal(tooLong.status, 400);
  assert.equal(json(tooLong).error, "invalid commit message");

  const empty = await commit(JSON.stringify({ message: "   " }));
  assert.equal(empty.status, 400);
  assert.equal(json(empty).error, "commit message must not be empty");
});

test("mutation endpoints apply membership checks and report success", async () => {
  const invalid = await request(server, "/api/repo/repo/work/untracked?file=../escape", {
    method: "POST",
    token: server.token,
  });
  assert.equal(invalid.status, 400);
  assert.equal(json(invalid).error, "invalid file path");

  const tracked = await request(server, "/api/repo/repo/work/untracked?file=tracked.txt", {
    method: "POST",
    token: server.token,
  });
  assert.equal(tracked.status, 400);
  assert.match(json(tracked).error, /^not an untracked file: tracked\.txt$/);

  const staged = await request(server, "/api/repo/repo/work/untracked?file=untracked.txt", {
    method: "POST",
    token: server.token,
  });
  assert.equal(staged.status, 200);
  assert.deepEqual(json(staged), { ok: true, file: "untracked.txt" });

  const unstage = await request(server, "/api/repo/repo/work/added?file=added.txt", {
    method: "DELETE",
    token: server.token,
  });
  assert.equal(unstage.status, 200);
  assert.deepEqual(json(unstage), { ok: true, file: "added.txt" });

  writeFileSync(path.join(sandbox, "repo", "extra.txt"), "extra\n");
  const remove = await request(server, "/api/repo/repo/work/untracked?file=extra.txt", {
    method: "DELETE",
    token: server.token,
  });
  assert.equal(remove.status, 200);
  assert.deepEqual(json(remove), { ok: true, file: "extra.txt" });
  assert.equal(existsSync(path.join(sandbox, "repo", "extra.txt")), false);

  const browse = await request(server, "/api/bogus", { token: server.token });
  assert.equal(browse.status, 404);
});

test("a successful commit is visible through the log", async () => {
  const response = await request(server, "/api/repo/repo/work/commit", {
    method: "POST",
    token: server.token,
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ message: "  second commit  " }),
  });
  assert.equal(response.status, 200);
  assert.deepEqual(json(response), { ok: true });

  const log = await request(server, "/api/repo/repo/log", { token: server.token });
  assert.equal(json(log).commits.length, 2);
  assert.equal(json(log).commits[0].subject, "second commit");
});

test("access log prints one route-pattern line per request and --quiet is silent", async () => {
  const logged = await startServer(sandbox, { quiet: false, cwd: tmpdir() });
  try {
    await request(logged, "/api/health", { token: logged.token });
    await request(logged, "/api/repo/repo/work", { token: logged.token });
    await sleep(300);
    const lines = logged.stderr().trim().split("\n").filter(Boolean);
    assert.equal(lines.length, 2, `expected two log lines, got: ${JSON.stringify(lines)}`);
    assert.match(lines[0], /^GET \/api\/health 200 \d+ms$/);
    assert.match(lines[1], /^GET \/api\/repo\/:id\/work 200 \d+ms$/);
    assert.ok(!lines[1].includes("/api/repo/repo/"), "concrete ids must not be logged");
  } finally {
    await stop(logged);
  }

  // The suite server ran with --quiet and its stderr stayed empty.
  assert.equal(server.stderr(), "");
});

test("port 0 reports the real assigned port", () => {
  assert.ok(server.port > 0);
  assert.equal(server.url, `http://127.0.0.1:${server.port}`);
  assert.match(server.stdout(), /NODE_LISTENING=[A-Za-z0-9_-]{24}/);
});
