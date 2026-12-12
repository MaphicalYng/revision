/**
 * Implementation backends for the golden fixtures.
 *
 * A scenario describes *what* to observe; the backend decides *who* answers.
 * The Node reference is the source of truth and is the default; the Rust
 * backend drives `revision-golden` (core operations) and
 * `revision-internal serve` (HTTP) so the same fixture, the same normaliser and
 * the same observation ids produce a comparable dump.
 *
 * Both backends share one contract:
 *
 *   startServer(root)          -> {url, headers, close()}
 *   startServerValidation(root)-> {listening: true}
 *   listRepos(path)            -> RepoInfo[]
 *   branches(path)             -> BranchInfo[]
 *   log(path, branch, skip)    -> {commits, hasMore}
 *   workStatus(path)           -> WorkStatus
 *   remoteUrl(path)            -> string | null
 *   parseGitDiff(raw)          -> FileDiff[]
 *   toSideBySide(raw)          -> SideBySideRow[]
 *   countChanges(raw)          -> {additions, deletions}
 *   wordSpans(a, b)            -> WordSpans | null
 *
 * A method either returns the value or throws something carrying
 * `{name, code, message}`; the observation recorder turns a throw into
 * `{error: {name, code, message}}`. Errors are never rewritten here, so an
 * implementation difference stays visible in the golden comparison.
 */

import { spawn } from "node:child_process";
import path from "node:path";

/** Repository root of this project. */
export const PROJECT_ROOT = path.resolve(import.meta.dirname, "../../..");

/** Where `cargo build` puts the harness binaries. */
export const DEFAULT_GOLDEN_BIN = path.join(PROJECT_ROOT, "target", "debug", "revision-golden");
export const DEFAULT_INTERNAL_BIN = path.join(PROJECT_ROOT, "target", "debug", "revision-internal");

/** Backend names accepted by the CLI. */
export const BACKENDS = ["node", "rust"];

// ------------------------------------------------------------------ node ---

/**
 * The reference implementation: the compiled `dist/**` modules, unchanged.
 * Nothing is re-implemented here — every call goes straight to the code the
 * checked-in golden was produced from.
 */
export async function createNodeBackend() {
  const git = await import("../../../dist/git.js");
  const diff = await import("../../../dist/diff.js");
  const server = await import("../../../dist/server.js");

  const startServer = async (root) => {
    const { server: instance, url } = await server.startServer({
      root,
      host: "127.0.0.1",
      port: 0,
      token: null,
    });
    return {
      url,
      headers: {},
      async close() {
        instance.closeIdleConnections();
        instance.closeAllConnections();
        if (!instance.listening) return;
        await new Promise((resolve, reject) => instance.close((error) => (error ? reject(error) : resolve())));
      },
    };
  };

  return {
    name: "node",
    startServer,
    async startServerValidation(root) {
      const started = await startServer(root);
      await started.close();
      return { listening: true };
    },
    listRepos: (repo) => git.listRepos(repo),
    branches: (repo) => git.branches(repo),
    log: (repo, branch, skip) => git.log(repo, branch, skip),
    workStatus: (repo) => git.workStatus(repo),
    remoteUrl: (repo) => git.remoteUrl(repo),
    parseGitDiff: (raw) => diff.parseGitDiff(raw),
    toSideBySide: (raw) => diff.toSideBySide(diff.parseGitDiff(raw)[0]?.hunks ?? []),
    countChanges: (raw) => diff.countChanges(diff.parseGitDiff(raw)[0]?.hunks ?? []),
    wordSpans: (a, b) => diff.wordSpans(a, b),
  };
}

// ------------------------------------------------------------------ rust ---

/** Run one batch through `revision-golden` and return the raw result entries. */
function runGoldenBinary(binary, calls) {
  return new Promise((resolve, reject) => {
    const child = spawn(binary, [], { stdio: ["pipe", "pipe", "pipe"] });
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
    child.on("error", (error) => {
      reject(new Error(`cannot run ${binary}: ${error.message}`));
    });
    child.on("close", (code) => {
      if (code !== 0) {
        reject(new Error(`${binary} exited ${code}: ${stderr.trim() || "<no stderr>"}`));
        return;
      }
      let parsed;
      try {
        parsed = JSON.parse(stdout);
      } catch {
        reject(new Error(`${binary} did not print JSON: ${stdout.slice(0, 400)}`));
        return;
      }
      if (!Array.isArray(parsed?.results)) {
        reject(new Error(`${binary} response has no results array`));
        return;
      }
      resolve(parsed.results);
    });
    child.stdin.end(JSON.stringify({ calls }));
  });
}

/** Turn a `{"error": {...}}` entry back into a real error carrying the native facts. */
function raise(entry) {
  const described = entry?.error ?? { name: "Error", code: null, message: "unknown harness failure" };
  const error = new Error(String(described.message));
  error.name = described.name ?? "Error";
  error.code = described.code ?? null;
  throw error;
}

/**
 * Spawn `revision-internal serve` and wait for the stdout handshake.
 * The process is killed in `close()`; nothing is left running on failure.
 */
async function startRustServer(binary, root) {
  const child = spawn(binary, ["serve", "--root", root, "--port", "0", "--quiet"], {
    stdio: ["ignore", "pipe", "pipe"],
  });
  child.stdout.setEncoding("utf8");
  child.stderr.setEncoding("utf8");

  const handshake = { token: null, port: null };
  let buffered = "";
  let stderr = "";

  const closed = new Promise((resolve) => child.on("close", resolve));

  const failure = (message) => Object.assign(new Error(message), { stderr });

  try {
    await new Promise((resolve, reject) => {
      const settle = () => {
        if (handshake.token !== null && handshake.port !== null) resolve();
      };
      child.stdout.on("data", (chunk) => {
        buffered += chunk;
        let index = buffered.indexOf("\n");
        while (index !== -1) {
          const line = buffered.slice(0, index);
          buffered = buffered.slice(index + 1);
          const token = /^NODE_LISTENING=(.*)$/.exec(line);
          const port = /^NODE_PORT=(\d+)$/.exec(line);
          if (token) handshake.token = token[1];
          else if (port) handshake.port = Number(port[1]);
          index = buffered.indexOf("\n");
        }
        settle();
      });
      child.stderr.on("data", (chunk) => {
        stderr += chunk;
      });
      child.on("error", (error) => reject(failure(`cannot run ${binary}: ${error.message}`)));
      child.on("close", (code) => {
        reject(failure(`${binary} exited ${code} before the handshake: ${stderr.trim() || "<no stderr>"}`));
      });
      settle();
    });
  } catch (error) {
    child.kill("SIGKILL");
    await closed;
    throw error;
  }

  const closedAfterKill = closed;
  return {
    url: `http://127.0.0.1:${handshake.port}`,
    headers: { authorization: `Bearer ${handshake.token}` },
    async close() {
      if (child.exitCode !== null || child.signalCode !== null) {
        await closedAfterKill;
        return;
      }
      child.kill("SIGTERM");
      const timer = setTimeout(() => child.kill("SIGKILL"), 5_000);
      timer.unref?.();
      try {
        await closedAfterKill;
      } finally {
        clearTimeout(timer);
      }
    },
  };
}

/**
 * The Rust implementation, driven through the two native binaries.
 *
 * `revision-golden` answers the core-level observations; HTTP observations go
 * over a real socket to `revision-internal serve`, including bearer-token
 * authentication, so no route or business rule is re-implemented in JavaScript.
 */
export function createRustBackend({ goldenBin = null, internalBin = null } = {}) {
  const golden = goldenBin ?? process.env.REVISION_GOLDEN_BIN ?? DEFAULT_GOLDEN_BIN;
  const internal = internalBin ?? process.env.REVISION_INTERNAL_BIN ?? DEFAULT_INTERNAL_BIN;

  const call = async (spec) => {
    const [entry] = await runGoldenBinary(golden, [spec]);
    if (entry && "error" in entry) raise(entry);
    return entry?.value ?? null;
  };

  return {
    name: "rust",
    goldenBinary: golden,
    internalBinary: internal,
    /** Batch entry point; one spawn for many calls. */
    async runBatch(calls) {
      const entries = await runGoldenBinary(golden, calls);
      return entries.map((entry) => (entry && "error" in entry ? { error: entry.error } : { value: entry?.value ?? null }));
    },
    startServer: (root) => startRustServer(internal, root),
    startServerValidation: async (root) => {
      await call({ kind: "startServer", path: root });
      return { listening: true };
    },
    listRepos: (repo) => call({ kind: "listRepos", path: repo }),
    branches: (repo) => call({ kind: "branches", path: repo }),
    log: (repo, branch, skip) => call({ kind: "log", path: repo, branch, skip }),
    workStatus: (repo) => call({ kind: "workStatus", path: repo }),
    remoteUrl: (repo) => call({ kind: "remoteUrl", path: repo }),
    parseGitDiff: (raw) => call({ kind: "parseGitDiff", raw }),
    toSideBySide: (raw) => call({ kind: "toSideBySide", raw }),
    countChanges: (raw) => call({ kind: "countChanges", raw }),
    wordSpans: (a, b) => call({ kind: "wordSpans", a, b }),
  };
}

/** Build a backend by name. */
export async function createBackend(name = "node", options = {}) {
  if (name === "node") return createNodeBackend();
  if (name === "rust") return createRustBackend(options);
  throw new Error(`unknown backend: ${name}; known: ${BACKENDS.join(", ")}`);
}
