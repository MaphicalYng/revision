import test, { after, before } from "node:test";
import assert from "node:assert/strict";
import { execFileSync, spawn, spawnSync } from "node:child_process";
import {
  closeSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  openSync,
  readFileSync,
  readSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import net from "node:net";
import path from "node:path";
import { fileURLToPath } from "node:url";

/**
 * npm packaging tests.
 *
 * Everything runs from local tarballs with `--offline`: no publish registry is
 * contacted and no unpublished platform version is required.
 */

const ROOT = path.resolve(fileURLToPath(new URL("..", import.meta.url)));
const VERSION = JSON.parse(readFileSync(path.join(ROOT, "package.json"), "utf8")).version;
const PLATFORMS = {
  "darwin-arm64": { os: "darwin", cpu: "arm64", executable: "revision" },
  "darwin-x64": { os: "darwin", cpu: "x64", executable: "revision" },
  "win32-x64": { os: "win32", cpu: "x64", executable: "revision.exe" },
  "linux-x64": { os: "linux", cpu: "x64", executable: "revision" },
};

const HOST_DIR = {
  "darwin-arm64": "darwin-arm64",
  "darwin-x64": "darwin-x64",
  "win32-x64": "win32-x64",
  "linux-x64": "linux-x64",
}[`${process.platform}-${process.arch}`];

const CARGO_TARGETS = {
  "darwin-arm64": "aarch64-apple-darwin",
  "darwin-x64": "x86_64-apple-darwin",
  "win32-x64": "x86_64-pc-windows-msvc",
  "linux-x64": "x86_64-unknown-linux-gnu",
};

if (!HOST_DIR) {
  throw new Error(`tests require a supported host, got ${process.platform}/${process.arch}`);
}

let workspace;
let mainTarball;
let platformTarball;

function npm(args, options) {
  return execFileSync("npm", args, {
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
    ...options,
  });
}

function pack(directory, destination) {
  const output = npm(
    ["pack", "--json", "--silent", "--pack-destination", destination],
    { cwd: directory },
  );
  const info = JSON.parse(output)[0];
  return {
    tarball: path.join(destination, info.filename),
    files: info.files.map((file) => file.path),
    entryCount: info.entryCount,
    size: info.size,
  };
}

/** Read os/cpu out of a Mach-O, ELF or PE header. */
function binaryImage(file) {
  const fd = openSync(file, "r");
  try {
    const header = Buffer.alloc(64);
    readSync(fd, header, 0, header.length, 0);
    if (header.readUInt32LE(0) === 0xfeedfacf) {
      const cpu = header.readUInt32LE(4);
      return {
        os: "darwin",
        cpu: cpu === 0x0100000c ? "arm64" : cpu === 0x01000007 ? "x64" : `cputype-${cpu}`,
      };
    }
    if (header[0] === 0x7f && header[1] === 0x45 && header[2] === 0x4c && header[3] === 0x46) {
      const machine = header.readUInt16LE(18);
      return {
        os: "linux",
        cpu: machine === 62 ? "x64" : machine === 183 ? "arm64" : `e_machine-${machine}`,
      };
    }
    if (header[0] === 0x4d && header[1] === 0x5a) {
      const pe = Buffer.alloc(6);
      readSync(fd, pe, 0, pe.length, header.readUInt32LE(0x3c));
      const machine = pe.readUInt16LE(4);
      return {
        os: "win32",
        cpu: machine === 0x8664 ? "x64" : machine === 0xaa64 ? "arm64" : `machine-${machine}`,
      };
    }
    return { os: "unknown", cpu: "unknown" };
  } finally {
    closeSync(fd);
  }
}

function makeProject(name) {
  const directory = path.join(workspace, name);
  mkdirSync(directory, { recursive: true });
  writeFileSync(
    path.join(directory, "package.json"),
    `${JSON.stringify({ name, private: true, version: "0.0.0" }, null, 2)}\n`,
  );
  return directory;
}

function install(directory, args) {
  npm(
    [
      "install",
      "--offline",
      "--no-audit",
      "--no-fund",
      "--silent",
      "--cache",
      path.join(workspace, "npm-cache"),
      ...args,
    ],
    { cwd: directory },
  );
}

function launcher(directory) {
  return path.join(directory, "node_modules/@maphicalyng/revision/bin/revision.js");
}

function runLauncher(directory, args) {
  return spawnSync(process.execPath, [launcher(directory), ...args], {
    cwd: directory,
    encoding: "utf8",
  });
}

function freePort() {
  return new Promise((resolve, reject) => {
    const probe = net.createServer();
    probe.once("error", reject);
    probe.listen(0, "127.0.0.1", () => {
      const { port } = probe.address();
      probe.close(() => resolve(port));
    });
  });
}

function portAccepts(port) {
  return new Promise((resolve) => {
    const socket = net.connect({ host: "127.0.0.1", port });
    socket.once("connect", () => {
      socket.destroy();
      resolve(true);
    });
    socket.once("error", () => resolve(false));
  });
}

async function waitForPortClosed(port) {
  for (let attempt = 0; attempt < 100; attempt += 1) {
    if (!(await portAccepts(port))) return true;
    await new Promise((resolve) => setTimeout(resolve, 50));
  }
  return false;
}

/** Copy the packaging script and the four manifests, with no staged binaries. */
function packagingSandbox() {
  const directory = mkdtempSync(path.join(tmpdir(), "revision-package-check-"));
  mkdirSync(path.join(directory, "scripts"), { recursive: true });
  copyFileSync(
    path.join(ROOT, "scripts/package-native.mjs"),
    path.join(directory, "scripts/package-native.mjs"),
  );
  copyFileSync(path.join(ROOT, "package.json"), path.join(directory, "package.json"));
  for (const name of Object.keys(PLATFORMS)) {
    mkdirSync(path.join(directory, "npm", name), { recursive: true });
    copyFileSync(
      path.join(ROOT, "npm", name, "package.json"),
      path.join(directory, "npm", name, "package.json"),
    );
  }
  return directory;
}

before(() => {
  workspace = mkdtempSync(path.join(tmpdir(), "revision-npm-test-"));
  const generated = execFileSync(
    "node",
    [path.join(ROOT, "scripts/package-native.mjs")],
    { cwd: ROOT, encoding: "utf8" },
  );
  assert.match(generated, /staged \d+ bytes/);
  const main = pack(ROOT, workspace);
  const platform = pack(path.join(ROOT, "npm", HOST_DIR), workspace);
  mainTarball = main;
  platformTarball = platform;
});

after(() => {
  if (workspace) rmSync(workspace, { recursive: true, force: true });
});

test("main package pins exact platform versions and ships no binaries", () => {
  const pkg = JSON.parse(readFileSync(path.join(ROOT, "package.json"), "utf8"));
  assert.equal(pkg.name, "@maphicalyng/revision");
  assert.equal(pkg.version, VERSION);
  assert.deepEqual(pkg.optionalDependencies, {
    "@maphicalyng/revision-darwin-arm64": VERSION,
    "@maphicalyng/revision-darwin-x64": VERSION,
    "@maphicalyng/revision-win32-x64": VERSION,
    "@maphicalyng/revision-linux-x64": VERSION,
  });
  for (const dependency of Object.values(pkg.optionalDependencies)) {
    assert.match(dependency, /^\d+\.\d+\.\d+$/, "platform pins must be exact versions");
  }

  for (const lifecycle of ["preinstall", "install", "postinstall"]) {
    assert.equal(pkg.scripts?.[lifecycle], undefined, `${lifecycle} would imply a download`);
  }
  assert.deepEqual(pkg.bin, { revision: "bin/revision.js" });
  assert.ok(!pkg.files.includes("dist"), "npm package must not ship the Node backend");
  assert.ok(pkg.files.includes("bin"));
});

test("each platform package declares only its own os/cpu and no bin", () => {
  for (const [directory, expected] of Object.entries(PLATFORMS)) {
    const manifestPath = path.join(ROOT, "npm", directory, "package.json");
    const manifest = JSON.parse(readFileSync(manifestPath, "utf8"));
    assert.equal(manifest.name, `@maphicalyng/revision-${directory}`);
    assert.equal(manifest.version, VERSION);
    assert.deepEqual(manifest.os, [expected.os]);
    assert.deepEqual(manifest.cpu, [expected.cpu]);
    assert.equal(manifest.bin, undefined, "platform packages must not claim the bin name");
    // The only lifecycle script allowed is the publish gate: a platform
    // package without its own binary must never reach the registry.
    assert.deepEqual(Object.keys(manifest.scripts ?? {}), ["prepublishOnly"]);
    assert.match(
      manifest.scripts.prepublishOnly,
      new RegExp(`package-native\\.mjs --check --target ${CARGO_TARGETS[directory]}$`),
    );
    for (const lifecycle of ["preinstall", "install", "postinstall"]) {
      assert.equal(manifest.scripts?.[lifecycle], undefined, `${lifecycle} would imply a download`);
    }
    if (directory === "linux-x64") {
      assert.deepEqual(manifest.libc, ["glibc"], "npm must skip this package on musl");
    } else {
      assert.equal(manifest.libc, undefined);
    }
    assert.ok(existsSync(path.join(ROOT, "npm", directory, "LICENSE")));
  }
});

test("a present platform binary matches its declared os/cpu; none are fabricated", () => {
  for (const [directory, expected] of Object.entries(PLATFORMS)) {
    const binary = path.join(ROOT, "npm", directory, "bin", expected.executable);
    if (!existsSync(binary)) continue;
    assert.ok(statSync(binary).size > 100_000, `${binary} should be a real executable`);
    assert.deepEqual(binaryImage(binary), { os: expected.os, cpu: expected.cpu });
  }
  const hostBinary = path.join(ROOT, "npm", HOST_DIR, "bin", PLATFORMS[HOST_DIR].executable);
  assert.ok(existsSync(hostBinary), `host binary should be staged at ${hostBinary}`);
});

test("main tarball contains the launcher, docs and no Node backend or binary", () => {
  assert.equal(mainTarball.entryCount, mainTarball.files.length);
  assert.ok(mainTarball.files.includes("bin/revision.js"));
  assert.ok(mainTarball.files.includes("package.json"));
  assert.ok(mainTarball.files.includes("LICENSE"));
  assert.ok(!mainTarball.files.some((file) => file.startsWith("dist/")));
  assert.ok(!mainTarball.files.some((file) => /\.(node|exe)$/.test(file)));
  assert.ok(!mainTarball.files.some((file) => file.includes("revision-darwin")));
  assert.ok(mainTarball.entryCount < 20, "main package stays small");
});

test("host platform tarball contains exactly its binary, manifest and licence", () => {
  assert.deepEqual(platformTarball.files.sort(), ["LICENSE", "bin/revision", "package.json"].sort());
  const binary = path.join(ROOT, "npm", HOST_DIR, "bin", "revision");
  assert.deepEqual(binaryImage(binary), {
    os: PLATFORMS[HOST_DIR].os,
    cpu: PLATFORMS[HOST_DIR].cpu,
  });
  assert.ok(statSync(binary).size > 1_000_000);
});

test("installing both local tarballs offline yields a working native CLI", () => {
  const project = makeProject("full-install");
  install(project, [mainTarball.tarball, platformTarball.tarball]);

  const version = runLauncher(project, ["--version"]);
  assert.equal(version.status, 0, version.stderr);
  assert.equal(version.stdout, `${VERSION}\n`);

  const help = runLauncher(project, ["--help"]);
  assert.equal(help.status, 0);
  assert.match(help.stdout, /Usage\n  revision \[dir\] \[options\]/);

  const portZero = runLauncher(project, ["--no-open", "--port", "0"]);
  assert.equal(portZero.status, 2, "exit code passes through the launcher");
  assert.match(portZero.stderr, /invalid port: 0/);

  const unknown = runLauncher(project, ["--bogus"]);
  assert.equal(unknown.status, 2);
  assert.match(unknown.stderr, /unknown option: --bogus/);
});

test("installing without optional packages fails with actionable guidance", () => {
  const project = makeProject("no-optional");
  install(project, ["--omit=optional", mainTarball.tarball]);

  const result = runLauncher(project, ["--version"]);
  assert.equal(result.status, 1);
  assert.match(
    result.stderr,
    new RegExp(`missing optional platform package @maphicalyng/revision-${HOST_DIR}`),
  );
  assert.match(result.stderr, /Supported targets: darwin-arm64, darwin-x64, win32-x64, linux-x64/);
  assert.match(result.stderr, /npm install -g @maphicalyng\/revision --include=optional/);
  assert.match(result.stderr, /--omit=optional/);
});

test("a platform version mismatch is rejected instead of guessing", () => {
  const project = makeProject("version-mismatch");
  install(project, [mainTarball.tarball, platformTarball.tarball]);
  const manifestPath = path.join(
    project,
    `node_modules/@maphicalyng/revision-${HOST_DIR}/package.json`,
  );
  const manifest = JSON.parse(readFileSync(manifestPath, "utf8"));
  manifest.version = "9.9.9";
  writeFileSync(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`);

  const result = runLauncher(project, ["--version"]);
  assert.equal(result.status, 1);
  assert.match(result.stderr, /version mismatch/);
  assert.match(result.stderr, new RegExp(`${VERSION} but @maphicalyng/revision-${HOST_DIR} is 9\\.9\\.9`));
});

test("a missing native binary is reported as a corrupt installation", () => {
  const project = makeProject("corrupt");
  install(project, [mainTarball.tarball, platformTarball.tarball]);
  const binary = path.join(
    project,
    `node_modules/@maphicalyng/revision-${HOST_DIR}/bin/revision`,
  );
  rmSync(binary);
  const result = runLauncher(project, ["--version"]);
  assert.equal(result.status, 1);
  assert.match(result.stderr, /corrupt installation: missing native binary/);

  // A non-executable file is also corrupt, not silently executed.
  copyFileSync(path.join(ROOT, "LICENSE"), binary);
  const notExecutable = runLauncher(project, ["--version"]);
  assert.equal(notExecutable.status, 1);
  assert.match(notExecutable.stderr, /not executable/);
});

test("the launcher never downloads or falls back to a JS backend", () => {
  const source = readFileSync(path.join(ROOT, "bin/revision.js"), "utf8");
  assert.ok(!/https?:\/\//.test(source), "launcher must not contain URLs");
  assert.ok(!/registry\.npmjs\.org/.test(source), "launcher must not resolve a registry URL");
  // The reinstall hint is plain text; no process is spawned to fetch packages.
  assert.ok(!/spawn\(\s*["']npm["']|execFile\(\s*["']npm["']|execSync/.test(source));
  assert.ok(!source.includes("dist/"), "launcher must not fall back to the Node backend");
  assert.ok(source.includes("shell: false"), "spawn must not use a shell");
});

test("the release gate checks the page asset, all native targets and versions", () => {
  const pkg = JSON.parse(readFileSync(path.join(ROOT, "package.json"), "utf8"));
  const gate = pkg.scripts.prepublishOnly;
  assert.match(gate, /node scripts\/build-page\.mjs --check/, "stale embedded page must fail publish");
  assert.match(
    gate,
    /node scripts\/package-native\.mjs --check --all/,
    "every platform package needs its own binary before publish",
  );
  assert.match(gate, /node scripts\/sync-version\.mjs --check/, "versions must be in lockstep");
});

test("package-native --check fails non-zero for every target with no staged binary", () => {
  const sandbox = packagingSandbox();
  try {
    // No binaries anywhere: the all-target gate must refuse to pass.
    const all = spawnSync(
      "node",
      [path.join(sandbox, "scripts/package-native.mjs"), "--check", "--all"],
      { encoding: "utf8" },
    );
    assert.notEqual(all.status, 0, "an empty release tree must fail --check --all");
    for (const name of Object.keys(PLATFORMS)) {
      assert.match(all.stderr, new RegExp(`missing staged binary .*npm/${name}/bin`));
    }

    // A single platform package cannot be published without its binary either.
    const single = spawnSync(
      "node",
      [
        path.join(sandbox, "scripts/package-native.mjs"),
        "--check",
        "--target",
        CARGO_TARGETS["darwin-x64"],
      ],
      { encoding: "utf8" },
    );
    assert.notEqual(single.status, 0);
    assert.match(single.stderr, /missing staged binary .*npm\/darwin-x64\/bin/);
  } finally {
    rmSync(sandbox, { recursive: true, force: true });
  }
});

test("package-native --check --all passes only when all four binaries exist", () => {
  const staged = Object.entries(PLATFORMS).filter(([directory, info]) =>
    existsSync(path.join(ROOT, "npm", directory, "bin", info.executable)),
  ).length;
  const result = spawnSync(
    "node",
    [path.join(ROOT, "scripts/package-native.mjs"), "--check", "--all"],
    { encoding: "utf8" },
  );
  assert.equal(
    result.status === 0,
    staged === Object.keys(PLATFORMS).length,
    `gate must require all four binaries; staged=${staged}. stderr=${result.stderr}`,
  );
  if (staged === Object.keys(PLATFORMS).length) {
    for (const [directory, info] of Object.entries(PLATFORMS)) {
      assert.match(result.stdout, new RegExp(`npm/${directory}/bin/${info.executable}`));
    }
  }
});

test(
  "the launcher forwards SIGTERM so the native server exits and frees its port",
  { skip: process.platform === "win32" ? "POSIX signal semantics" : false },
  async () => {
    const project = makeProject("launcher-signal");
    install(project, [mainTarball.tarball, platformTarball.tarball]);
    const port = await freePort();
    const child = spawn(
      process.execPath,
      [launcher(project), "--no-open", "--token", "signal-token", "--port", String(port)],
      { cwd: project, stdio: ["ignore", "pipe", "pipe"] },
    );
    try {
      let buffered = "";
      await new Promise((resolve, reject) => {
        const timer = setTimeout(
          () => reject(new Error(`no listen line; got ${buffered}`)),
          30_000,
        );
        child.stdout.setEncoding("utf8");
        child.stderr.setEncoding("utf8");
        child.stderr.on("data", (chunk) => {
          buffered += chunk;
        });
        child.stdout.on("data", (chunk) => {
          buffered += chunk;
          if (/listen  : /.test(buffered)) {
            clearTimeout(timer);
            resolve();
          }
        });
        child.once("exit", (code) => {
          clearTimeout(timer);
          reject(new Error(`launcher exited early with ${code}: ${buffered}`));
        });
      });

      assert.ok(await portAccepts(port), "the native server must be listening first");

      // Only the launcher gets the signal, exactly like systemd / `kill -TERM`.
      child.kill("SIGTERM");
      const exit = await new Promise((resolve) => child.once("exit", (code, signal) => resolve({ code, signal })));
      assert.equal(exit.code, 0, `the launcher must pass through the clean exit, got ${JSON.stringify(exit)}`);
      assert.ok(
        await waitForPortClosed(port),
        "the native child must be gone, not orphaned on the old port",
      );
    } finally {
      if (child.exitCode === null) child.kill("SIGKILL");
    }
  },
);
