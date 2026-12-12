/**
 * Observation helpers: every golden entry is `{id, call, result}` where
 * `result` is the normalised return value of one contract call.
 *
 * API observations go through a real HTTP server rather than a re-implementation,
 * so the reference data is produced by the code under test, not by a parallel
 * copy of its logic. Which server (and which core) answers is the backend's
 * decision — see `./backend.mjs`. This module stays implementation-agnostic: it
 * never imports `dist/**`, so switching backends cannot change the observations
 * themselves.
 */

import { repoState } from "./git.mjs";

/**
 * Per-server request headers (the Rust server requires a bearer token). Keyed by
 * base URL so scenarios keep passing `server.url` exactly as before.
 */
const serverHeaders = new Map();

function registerServer(url, headers) {
  serverHeaders.set(url, { ...(headers ?? {}) });
}

function unregisterServer(url) {
  serverHeaders.delete(url);
}

/** Start the implementation's server for `root` through the backend. */
export async function startFixtureServer(backend, root) {
  const started = await backend.startServer(root);
  registerServer(started.url, started.headers);
  return {
    url: started.url,
    headers: { ...(started.headers ?? {}) },
    async close() {
      unregisterServer(started.url);
      await started.close();
    },
  };
}

/**
 * One HTTP call, keeping the parts of the response that are contract data.
 * `contentType` is recorded only when it deviates from the JSON default so
 * the golden files stay readable.
 */
export async function httpCall(baseUrl, { method = "GET", path: apiPath, body } = {}) {
  const init = { method, headers: { ...(serverHeaders.get(baseUrl) ?? {}) } };
  if (body !== undefined) {
    init.headers["content-type"] = "application/json";
    init.body = typeof body === "string" ? body : JSON.stringify(body);
  }
  const response = await fetch(baseUrl + apiPath, init);
  const text = await response.text();
  let parsed;
  try {
    parsed = JSON.parse(text);
  } catch {
    parsed = text;
  }
  const result = { status: response.status, body: parsed };
  const contentType = response.headers.get("content-type");
  if (contentType && contentType !== "application/json; charset=utf-8") result.contentType = contentType;
  if (response.status === 401) result.wwwAuthenticate = response.headers.get("www-authenticate");
  return result;
}

/**
 * Build an observation from an HTTP call.
 * `summarize` projects the raw response before it is stored, which keeps
 * 100-commit pages readable while still pinning order via the sha list.
 */
export async function apiObservation(baseUrl, id, options, summarize) {
  const result = await httpCall(baseUrl, options);
  return { id, call: describeCall(options), result: summarize ? summarize(result) : result };
}

/** Compact projection for a log page: full entries stay only on the first page. */
export function summarizeLogPage(result) {
  const commits = result.body?.commits;
  if (!Array.isArray(commits)) return result;
  return {
    status: result.status,
    body: {
      hasMore: result.body.hasMore,
      count: commits.length,
      shas: commits.map((commit) => commit.sha),
    },
  };
}


/** Build an observation from a direct module call (used for error/normalisation cases). */
export function moduleObservation(id, call, result) {
  return { id, call, result };
}

/** `GET /api/repos` etc., with the body omitted from the label. */
function describeCall({ method = "GET", path, body }) {
  const suffix = body === undefined ? "" : " +json";
  return `${method} ${path}${suffix}`;
}

/** Repository state before/after a write operation, as one observation. */
export async function stateObservation(id, repo) {
  return moduleObservation(id, "repoState(repo)", await repoState(repo));
}

/** Turn any throwable into a stable, comparable description. */
export function describeError(error) {
  return {
    name: error?.name ?? "Error",
    code: error?.code ?? null,
    message: String(error?.message ?? error),
  };
}

/** Read-only API surface for one repository. Keeping this in one place means
 * every scenario observes the same endpoints in the same order. */
export async function observeRepoReadModel(baseUrl, id) {
  const base = `/api/repo/${encodeURIComponent(id)}`;
  const observations = [];
  const add = async (suffix, path) => {
    observations.push(await apiObservation(baseUrl, `${id}${suffix}`, { path: base + path }));
  };
  await add(":branches", "/branches");
  await add(":log", "/log");
  await add(":work", "/work");
  await add(":diff-null", "/work/diff?file=");
  return observations;
}

/** Direct module observations used where the HTTP layer adds no information. */
export async function observeGitModule(backend, repo) {
  const observations = [];
  const record = async (id, call, fn) => {
    try {
      observations.push(moduleObservation(id, call, await fn()));
    } catch (error) {
      observations.push(moduleObservation(id, call, { error: describeError(error) }));
    }
  };
  await record("listRepos", "listRepos(repo)", () => backend.listRepos(repo));
  await record("branches", "branches(repo)", () => backend.branches(repo));
  await record("log", "log(repo, HEAD, 0)", () => backend.log(repo, "HEAD", 0));
  await record("workStatus", "workStatus(repo)", () => backend.workStatus(repo));
  await record("remoteUrl", "remoteUrl(repo)", () => backend.remoteUrl(repo));
  return observations;
}

/** Look up a commit detail through the HTTP API (used to derive fixture facts). */
export async function fetchCommitDetail(baseUrl, id, sha) {
  const result = await httpCall(baseUrl, { path: `/api/repo/${encodeURIComponent(id)}/commit/${sha}` });
  return result.body;
}
