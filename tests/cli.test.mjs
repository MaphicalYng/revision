import test, { after, before } from "node:test";
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import http from "node:http";
import net from "node:net";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

/**
 * CLI black-box tests: the real binaries, real exit codes, real sockets.
 * Covers the public contract (`revision`) and the host handshake
 * (`revision-internal serve`).
 */

const ROOT = path.resolve(fileURLToPath(new URL("..", import.meta.url)));

/**
 * The version contract has one source of truth: the root manifest. Reading it
 * here means a version bump never needs a test edit, while a binary built from
 * a different version still fails loudly.
 */
const PACKAGE_VERSION = JSON.parse(readFileSync(path.join(ROOT, "package.json"), "utf8")).version;

function nativeBinary(name) {
  const override = process.env.REVISION_NATIVE_BIN;
  if (override) {
    return name === "revision" ? override : path.join(path.dirname(override), name);
  }
  const binary = path.join(ROOT, "target", "debug", name);
  if (!existsSync(binary)) {
    execFileSync("cargo", ["build", "-p", "revision-cli", "--bins"], {
      cwd: ROOT,
      stdio: "inherit",
    });
  }
  return binary;
}

function run(binary, args, options = {}) {
  return new Promise((resolve, reject) => {
    const child = spawn(binary, args, {
      cwd: options.cwd ?? ROOT,
      stdio: ["ignore", "pipe", "pipe"],
    });
    let stdout = "";
    let stderr = "";
    const timer = setTimeout(() => {
      child.kill("SIGKILL");
      reject(new Error(`timeout running ${path.basename(binary)} ${args.join(" ")}`));
    }, options.timeout ?? 20_000);
    child.stdout.setEncoding("utf8");
    child.stderr.setEncoding("utf8");
    child.stdout.on("data", (chunk) => {
      stdout += chunk;
    });
    child.stderr.on("data", (chunk) => {
      stderr += chunk;
    });
    child.on("exit", (code, signal) => {
      clearTimeout(timer);
      resolve({ code, signal, stdout, stderr });
    });
  });
}

function waitFor(child, pattern, label) {
  return new Promise((resolve, reject) => {
    let buffered = "";
    const timer = setTimeout(
      () => reject(new Error(`timeout waiting for ${label}; got: ${buffered}`)),
      30_000,
    );
    const onData = (chunk) => {
      buffered += chunk.toString("utf8");
      const match = pattern.exec(buffered);
      if (match) {
        clearTimeout(timer);
        child.stdout.off("data", onData);
        resolve({ match, buffered });
      }
    };
    child.stdout.on("data", onData);
    child.once("exit", (code) => {
      clearTimeout(timer);
      reject(new Error(`exited with ${code} while waiting for ${label}`));
    });
  });
}

function stop(child) {
  return new Promise((resolve) => {
    if (!child || child.exitCode !== null) {
      resolve({ code: child?.exitCode ?? null });
      return;
    }
    const timer = setTimeout(() => child.kill("SIGKILL"), 10_000);
    child.once("exit", (code, signal) => {
      clearTimeout(timer);
      resolve({ code, signal });
    });
    child.kill("SIGTERM");
  });
}

function request(port, requestPath, { token, method = "GET" } = {}) {
  return new Promise((resolve, reject) => {
    const req = http.request(
      {
        host: "127.0.0.1",
        port,
        path: requestPath,
        method,
        headers: token ? { authorization: `Bearer ${token}` } : {},
      },
      (res) => {
        const chunks = [];
        res.on("data", (chunk) => chunks.push(chunk));
        res.on("end", () => resolve({ status: res.statusCode, body: Buffer.concat(chunks) }));
      },
    );
    req.on("error", reject);
    req.end();
  });
}

function freePort() {
  return new Promise((resolve, reject) => {
    const probe = net.createServer();
    probe.once("error", reject);
    probe.listen(0, "127.0.0.1", () => {
      const address = probe.address();
      probe.close(() => resolve(address.port));
    });
  });
}

function createRepo() {
  const sandbox = mkdtempSync(path.join(tmpdir(), "revision-cli-test-"));
  const repo = path.join(sandbox, "repo");
  execFileSync("mkdir", ["-p", repo]);
  execFileSync("git", ["init", "-q", repo], { stdio: "ignore" });
  execFileSync("git", ["-C", repo, "config", "user.name", "CLI Test"]);
  execFileSync("git", ["-C", repo, "config", "user.email", "cli@example.com"]);
  writeFileSync(path.join(repo, "a.txt"), "hello\n");
  execFileSync("git", ["-C", repo, "add", "a.txt"]);
  execFileSync("git", ["-C", repo, "commit", "-qm", "first commit"]);
  return { sandbox, repo };
}

let fixture;

before(async () => {
  const revision = await run(nativeBinary("revision"), ["--version"]);
  assert.equal(revision.code, 0, "the binary must be usable before the suite runs");
  assert.equal(
    revision.stdout,
    `${PACKAGE_VERSION}\n`,
    "the native binary must be built from the same version as package.json",
  );
  fixture = createRepo();
});

after(() => {
  if (fixture) rmSync(fixture.sandbox, { recursive: true, force: true });
});

test("--version and -v print the package version and exit 0", async () => {
  const expected = `${PACKAGE_VERSION}\n`;

  for (const flag of ["--version", "-v"]) {
    const result = await run(nativeBinary("revision"), [flag]);
    assert.equal(result.code, 0, `${flag} should exit 0`);
    assert.equal(result.stdout, expected, `${flag} should print exactly the package version`);
    assert.equal(result.stderr, "", `${flag} should not write to stderr`);
  }
});

test("--help keeps the reference usage, options and examples", async () => {
  const help = await run(nativeBinary("revision"), ["--help"]);
  assert.equal(help.code, 0);
  assert.ok(
    help.stdout.startsWith(`revision ${PACKAGE_VERSION} — web UI for local git repos`),
    `help should start with the package version: ${help.stdout.split("\n")[0]}`,
  );
  for (const needle of [
    "Usage\n  revision [dir] [options]",
    "-p, --port <n>     port (default 4777; walks up to +20 if busy)",
    "--host <ip>        bind address (default 127.0.0.1; use 0.0.0.0 for LAN)",
    "--token <secret>",
    "--no-auth",
    "--no-open",
    "-v, --version",
    "-h, --help",
    "Examples",
  ]) {
    assert.ok(help.stdout.includes(needle), `help should contain ${needle}`);
  }

  const short = await run(nativeBinary("revision"), ["-h"]);
  assert.equal(short.code, 0);
  assert.equal(short.stdout, help.stdout);
});

test("--no-open --port 0 fails loudly with exit 2 (port 0 is internal-only)", async () => {
  const result = await run(nativeBinary("revision"), ["--no-open", "--port", "0"]);
  assert.equal(result.code, 2, "public CLI must refuse port 0");
  assert.match(result.stderr, /^revision: invalid port: 0$/m);
  assert.match(result.stderr, /try "revision --help"/);
  assert.equal(result.stdout, "");
});

test("invalid arguments use the reference wording and exit 2", async () => {
  const cases = [
    { args: ["--port", "65536"], stderr: "revision: invalid port: 65536" },
    { args: ["--port", "abc"], stderr: "revision: invalid port: abc" },
    { args: ["--port"], stderr: "revision: invalid port: undefined" },
    { args: ["--nope"], stderr: "revision: unknown option: --nope" },
    { args: ["--token"], stderr: "revision: missing value for --token" },
    { args: ["--token", ""], stderr: "revision: --token must not be empty" },
    { args: ["--host"], stderr: "revision: missing value for --host" },
    { args: ["a", "b"], stderr: "revision: unexpected extra argument: b" },
  ];
  for (const entry of cases) {
    const result = await run(nativeBinary("revision"), entry.args);
    assert.equal(result.code, 2, `${entry.args.join(" ")} should exit 2`);
    assert.ok(
      result.stderr.includes(entry.stderr),
      `${entry.args.join(" ")} should print ${entry.stderr}, got: ${result.stderr}`,
    );
    assert.match(result.stderr, /try "revision --help"/);
  }
});

test("a missing or non-directory root exits 1", async () => {
  const missing = await run(nativeBinary("revision"), ["/definitely/not/here", "--no-open"]);
  assert.equal(missing.code, 1);
  assert.match(missing.stderr, /^revision: /);

  const file = path.join(fixture.repo, "a.txt");
  const notDirectory = await run(nativeBinary("revision"), [file, "--no-open"]);
  assert.equal(notDirectory.code, 1);
  assert.equal(notDirectory.stderr.trim(), `revision: not a directory: ${file}`);
});

test("public CLI serves on a real port, prints the token URL, and exits 0 on SIGTERM", async () => {
  const port = await freePort();
  const child = spawn(
    nativeBinary("revision"),
    ["--no-open", "--token", "<cli-test-token>", "--port", String(port)],
    { cwd: fixture.sandbox, stdio: ["ignore", "pipe", "pipe"] },
  );
  try {
    // Wait for the auth line: it is printed last, so the whole banner is buffered
    // by the time this resolves (the four `println!`s reach the pipe separately).
    const { buffered } = await waitFor(
      child,
      /auth    : token required[^\n]*\n/,
      "startup banner",
    );
    assert.ok(
      buffered.split("\n").includes(`revision ${PACKAGE_VERSION}`),
      `startup banner should carry revision ${PACKAGE_VERSION}: ${buffered}`,
    );
    assert.match(buffered, /^  serving : \.$/m);
    const listen = /listen  : http:\/\/127\.0\.0\.1:(\d+)\/\?token=%3Ccli-test-token%3E/.exec(buffered);
    assert.ok(listen, `startup banner should carry the token URL: ${buffered}`);
    const actualPort = Number(listen[1]);
    assert.ok(actualPort > 0);
    assert.match(buffered, /^  auth    : token required/m);

    const page = await request(actualPort, "/");
    assert.equal(page.status, 200);
    assert.ok(page.body.length > 100_000);

    const anonymous = await request(actualPort, "/api/health");
    assert.equal(anonymous.status, 401);

    const authorized = await request(actualPort, "/api/health", { token: "<cli-test-token>" });
    assert.equal(authorized.status, 200);
    assert.equal(authorized.body.toString("utf8"), '{"ok":true}');
  } finally {
    const exit = await stop(child);
    assert.equal(exit.code, 0, "SIGTERM should shut down cleanly");
  }
});

test("--no-auth disables the token and drops the auth banner line", async () => {
  const port = await freePort();
  const child = spawn(
    nativeBinary("revision"),
    ["--no-open", "--no-auth", "--port", String(port)],
    { cwd: fixture.sandbox, stdio: ["ignore", "pipe", "pipe"] },
  );
  try {
    const { buffered } = await waitFor(child, /listen  : /, "listen line");
    assert.ok(!buffered.includes("auth    :"), "no auth banner when authentication is off");
    assert.match(buffered, new RegExp(`listen  : http://127\\.0\\.0\\.1:${port}/\\n`));

    const health = await request(port, "/api/health");
    assert.equal(health.status, 200);
  } finally {
    await stop(child);
  }
});

test("revision-internal serve prints the handshake, accepts port 0 and keeps --quiet silent", async () => {
  const child = spawn(
    nativeBinary("revision-internal"),
    ["serve", "--root", fixture.sandbox, "--port", "0", "--quiet"],
    { cwd: tmpdir(), stdio: ["ignore", "pipe", "pipe"] },
  );
  let stderr = "";
  child.stderr.setEncoding("utf8");
  child.stderr.on("data", (chunk) => {
    stderr += chunk;
  });
  try {
    const { match } = await waitFor(
      child,
      /NODE_LISTENING=(\S+)\nNODE_PORT=(\d+)/,
      "internal handshake",
    );
    const token = match[1];
    const port = Number(match[2]);
    assert.match(token, /^[A-Za-z0-9_-]{24}$/);
    assert.ok(port > 0, "port 0 must be replaced with the real assigned port");

    const page = await request(port, "/");
    assert.equal(page.status, 200);
    const unauthorized = await request(port, "/api/health");
    assert.equal(unauthorized.status, 401);
    const authorized = await request(port, "/api/repos", { token });
    assert.equal(authorized.status, 200);

    await new Promise((resolve) => setTimeout(resolve, 200));
    assert.equal(stderr, "", "--quiet must not write access logs");
  } finally {
    const exit = await stop(child);
    assert.equal(exit.code, 0);
  }
});

test("revision-internal serve logs one route line per request unless quiet", async () => {
  const child = spawn(
    nativeBinary("revision-internal"),
    ["serve", "--root", fixture.sandbox, "--port", "0"],
    { cwd: tmpdir(), stdio: ["ignore", "pipe", "pipe"] },
  );
  let stderr = "";
  child.stderr.setEncoding("utf8");
  child.stderr.on("data", (chunk) => {
    stderr += chunk;
  });
  try {
    const { match } = await waitFor(
      child,
      /NODE_LISTENING=(\S+)\nNODE_PORT=(\d+)/,
      "internal handshake",
    );
    const token = match[1];
    const port = Number(match[2]);
    await request(port, "/api/health", { token });
    await new Promise((resolve) => setTimeout(resolve, 300));
    const lines = stderr.trim().split("\n").filter(Boolean);
    assert.equal(lines.length, 1, `one request, one line, got ${JSON.stringify(lines)}`);
    assert.match(lines[0], /^GET \/api\/health 200 \d+ms$/);
  } finally {
    await stop(child);
  }
});

test("revision-internal fails with exit 1 on a bad root", async () => {
  const result = await run(nativeBinary("revision-internal"), [
    "serve",
    "--root",
    "/definitely/not/here",
    "--port",
    "0",
    "--quiet",
  ]);
  assert.equal(result.code, 1);
  assert.match(result.stderr, /^revision-internal: /);
  assert.equal(result.stdout, "");
});

/** Spawn the public CLI and resolve once the banner printed the real port. */
async function startPublic(args) {
  const child = spawn(nativeBinary("revision"), args, {
    cwd: fixture.sandbox,
    stdio: ["ignore", "pipe", "pipe"],
  });
  let stderr = "";
  child.stderr.setEncoding("utf8");
  child.stderr.on("data", (chunk) => {
    stderr += chunk;
  });
  const { buffered } = await waitFor(child, /listen  : http:\/\/127\.0\.0\.1:(\d+)\//, "listen line");
  const port = Number(/listen  : http:\/\/127\.0\.0\.1:(\d+)\//.exec(buffered)[1]);
  return { child, port, buffered, stderr: () => stderr };
}

async function waitForStderr(stderr, pattern) {
  for (let attempt = 0; attempt < 40; attempt += 1) {
    if (pattern.test(stderr())) return true;
    await new Promise((resolve) => setTimeout(resolve, 50));
  }
  return pattern.test(stderr());
}

test("--no-auth before --token still requires the token (reference last-wins)", async () => {
  const { child, port } = await startPublic([
    "--no-open",
    "--no-auth",
    "--token",
    "<order-test-token>",
    "--port",
    String(await freePort()),
  ]);
  try {
    const anonymous = await request(port, "/api/health");
    assert.equal(anonymous.status, 401, "the later --token re-enables authentication");
    const authorized = await request(port, "/api/health", { token: "<order-test-token>" });
    assert.equal(authorized.status, 200);
  } finally {
    const exit = await stop(child);
    assert.equal(exit.code, 0);
  }
});

test("--token before --no-auth disables authentication (reference last-wins)", async () => {
  const { child, port, buffered } = await startPublic([
    "--no-open",
    "--token",
    "<order-test-token>",
    "--no-auth",
    "--port",
    String(await freePort()),
  ]);
  try {
    assert.ok(!buffered.includes("auth    :"), "the later --no-auth wins");
    const anonymous = await request(port, "/api/health");
    assert.equal(anonymous.status, 200);
  } finally {
    const exit = await stop(child);
    assert.equal(exit.code, 0);
  }
});

test("--host 0.0.0.0 prints a dialable 127.0.0.1 URL and warns about exposure", async () => {
  const { child, port, buffered, stderr } = await startPublic([
    "--no-open",
    "--no-auth",
    "--host",
    "0.0.0.0",
    "--port",
    String(await freePort()),
  ]);
  try {
    assert.match(
      buffered,
      /listen  : http:\/\/127\.0\.0\.1:\d+\/\n/,
      "a wildcard bind must be printed as a dialable loopback URL",
    );
    assert.ok(
      await waitForStderr(stderr, /warning: --no-auth on a non-loopback address/),
      `expected the non-loopback warning, got: ${stderr()}`,
    );
    const health = await request(port, "/api/health");
    assert.equal(health.status, 200, "the server still listens on the real socket");
  } finally {
    const exit = await stop(child);
    assert.equal(exit.code, 0);
  }
});
