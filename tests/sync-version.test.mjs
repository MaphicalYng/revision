import test from "node:test";
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import {
  copyFileSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

/**
 * scripts/sync-version.mjs regression tests.
 *
 * Every assertion runs against a throwaway fixture in a real temporary
 * directory, never against the checked-in version constant: the fixture root
 * starts at a deliberately unrelated version so a hardcoded "current release"
 * would fail here.
 */

const ROOT = path.resolve(fileURLToPath(new URL("..", import.meta.url)));
/** Fixture releases are unrelated to the repository version on purpose. */
const FIXTURE_VERSION = "9.8.7";
const STALE_VERSION = "0.1.0";
const PLATFORMS = ["darwin-arm64", "darwin-x64", "linux-x64", "win32-x64"];
const SCOPE = "@maphicalyng/revision-";
const PIN_NAMES = PLATFORMS.map((platform) => `${SCOPE}${platform}`);

const json = (value) => `${JSON.stringify(value, null, 2)}\n`;
const readJson = (file) => JSON.parse(readFileSync(file, "utf8"));
const readText = (file) => readFileSync(file, "utf8");

function rootManifest(version = FIXTURE_VERSION) {
  return {
    name: "@maphicalyng/revision",
    version,
    description: "fixture",
    type: "module",
    main: "bin/revision.js",
    files: ["bin", "docs"],
    optionalDependencies: {
      [PIN_NAMES[0]]: STALE_VERSION,
      [PIN_NAMES[1]]: STALE_VERSION,
      [PIN_NAMES[2]]: STALE_VERSION,
      [PIN_NAMES[3]]: STALE_VERSION,
      // Not a platform package: the sync must never repin it.
      fsevents: "^2.3.3",
    },
    engines: { node: ">=18" },
    scripts: { "version:sync": "node scripts/sync-version.mjs" },
    devDependencies: { typescript: "^5.6.0" },
  };
}

function lockFile() {
  const packages = {
    "": {
      name: "@maphicalyng/revision",
      version: STALE_VERSION,
      license: "MIT",
      optionalDependencies: {
        [PIN_NAMES[0]]: STALE_VERSION,
        [PIN_NAMES[1]]: STALE_VERSION,
        [PIN_NAMES[2]]: STALE_VERSION,
        [PIN_NAMES[3]]: STALE_VERSION,
        fsevents: "^2.3.3",
      },
      devDependencies: { typescript: "^5.6.0" },
    },
  };
  for (const platform of PLATFORMS) {
    packages[`node_modules/${SCOPE}${platform}`] = {
      version: STALE_VERSION,
      resolved: `https://registry.npmjs.org/${SCOPE}${platform}/-/revision-${platform}-${STALE_VERSION}.tgz`,
      license: "MIT",
      optional: true,
    };
  }
  // Decoys: neither may be touched by a version bump.
  packages["node_modules/fsevents"] = {
    version: "2.3.3",
    resolved: "https://registry.npmjs.org/fsevents/-/fsevents-2.3.3.tgz",
    license: "MIT",
    optional: true,
  };
  packages["node_modules/typescript"] = {
    version: "5.6.3",
    resolved: "https://registry.npmjs.org/typescript/-/typescript-5.6.3.tgz",
    license: "Apache-2.0",
  };
  return {
    name: "@maphicalyng/revision",
    version: STALE_VERSION,
    lockfileVersion: 3,
    requires: true,
    packages,
  };
}

function platformManifest(platform) {
  return {
    name: `${SCOPE}${platform}`,
    version: STALE_VERSION,
    description: `fixture native binary for ${platform}`,
    license: "MIT",
    engines: { node: ">=18" },
    files: ["bin", "LICENSE"],
    os: [platform.split("-")[0]],
    cpu: [platform.split("-")[1]],
    scripts: { prepublishOnly: "node ../../scripts/package-native.mjs --check" },
  };
}

const CARGO = `[workspace]
resolver = "2"
members = [
  "crates/revision-core",
  "apps/desktop/src-tauri",
]

[workspace.package]
version = "${STALE_VERSION}"
edition = "2021"
rust-version = "1.85"
license = "MIT"
`;

const TAURI = json({
  $schema: "https://schema.tauri.app/config/2",
  productName: "revision",
  version: STALE_VERSION,
  identifier: "com.maphicalyng.revision",
  bundle: { active: true, targets: "all" },
});

/** Build a complete, minimal tree the sync script can operate on. */
function makeFixture(t, version = FIXTURE_VERSION) {
  const directory = mkdtempSync(path.join(tmpdir(), "revision-sync-version-"));
  t.after(() => rmSync(directory, { recursive: true, force: true }));

  mkdirSync(path.join(directory, "scripts"), { recursive: true });
  copyFileSync(
    path.join(ROOT, "scripts/sync-version.mjs"),
    path.join(directory, "scripts/sync-version.mjs"),
  );
  mkdirSync(path.join(directory, "apps/desktop/src-tauri"), { recursive: true });
  for (const platform of PLATFORMS) {
    mkdirSync(path.join(directory, "npm", platform), { recursive: true });
    writeFileSync(
      path.join(directory, "npm", platform, "package.json"),
      json(platformManifest(platform)),
    );
  }
  writeFileSync(path.join(directory, "package.json"), json(rootManifest(version)));
  writeFileSync(path.join(directory, "package-lock.json"), json(lockFile()));
  writeFileSync(path.join(directory, "Cargo.toml"), CARGO);
  writeFileSync(path.join(directory, "apps/desktop/src-tauri/tauri.conf.json"), TAURI);
  return directory;
}

function run(directory, args = []) {
  return spawnSync(
    process.execPath,
    [path.join(directory, "scripts/sync-version.mjs"), ...args],
    { cwd: directory, encoding: "utf8" },
  );
}

function fixturePaths(directory) {
  return {
    manifest: path.join(directory, "package.json"),
    lock: path.join(directory, "package-lock.json"),
    cargo: path.join(directory, "Cargo.toml"),
    tauri: path.join(directory, "apps/desktop/src-tauri/tauri.conf.json"),
    npm: Object.fromEntries(
      PLATFORMS.map((platform) => [
        platform,
        path.join(directory, "npm", platform, "package.json"),
      ]),
    ),
  };
}

function snapshot(directory) {
  const files = fixturePaths(directory);
  return {
    manifest: readText(files.manifest),
    lock: readText(files.lock),
    cargo: readText(files.cargo),
    tauri: readText(files.tauri),
    npm: Object.fromEntries(
      Object.entries(files.npm).map(([platform, file]) => [platform, readText(file)]),
    ),
  };
}

/** Lines that differ between two texts; fails if the line count changes. */
function changedLines(before, after) {
  const left = before.split("\n");
  const right = after.split("\n");
  assert.equal(left.length, right.length, "sync must not add or remove lines");
  const changed = [];
  for (let index = 0; index < left.length; index += 1) {
    if (left[index] !== right[index]) {
      changed.push({ line: index + 1, before: left[index].trim(), after: right[index].trim() });
    }
  }
  return changed;
}

test("sync repins every version surface from the root package.json version", (t) => {
  const directory = makeFixture(t);
  const files = fixturePaths(directory);
  const before = snapshot(directory);

  const result = run(directory);
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stdout, new RegExp(`wrote ${FIXTURE_VERSION} to \\d+ file\\(s\\)`));

  // 1. Root optionalDependencies: the four platform pins are exact and current.
  const manifest = readJson(files.manifest);
  assert.equal(manifest.version, FIXTURE_VERSION, "the root version is the manual input");
  for (const name of PIN_NAMES) {
    assert.equal(manifest.optionalDependencies[name], FIXTURE_VERSION, `${name} must be pinned`);
  }
  assert.equal(
    manifest.optionalDependencies.fsevents,
    "^2.3.3",
    "a non-platform optional dependency must never be repinned",
  );

  // 2. Platform manifests: exact version, every other field untouched.
  for (const platform of PLATFORMS) {
    const platformPath = files.npm[platform];
    const platformData = readJson(platformPath);
    assert.equal(platformData.version, FIXTURE_VERSION);
    assert.equal(platformData.name, `${SCOPE}${platform}`);
    assert.deepEqual(platformData.os, [platform.split("-")[0]]);
    assert.deepEqual(platformData.cpu, [platform.split("-")[1]]);
    assert.deepEqual(Object.keys(platformData.scripts), ["prepublishOnly"]);
  }

  // 3. Lockfile: top level, root entry, platform pins, entries and resolved.
  const lock = readJson(files.lock);
  assert.equal(lock.version, FIXTURE_VERSION);
  assert.equal(lock.packages[""].version, FIXTURE_VERSION);
  for (const name of PIN_NAMES) {
    assert.equal(lock.packages[""].optionalDependencies[name], FIXTURE_VERSION);
    const entry = lock.packages[`node_modules/${name}`];
    assert.equal(entry.version, FIXTURE_VERSION);
    const platform = name.slice(SCOPE.length);
    assert.equal(
      entry.resolved,
      `https://registry.npmjs.org/${SCOPE}${platform}/-/revision-${platform}-${FIXTURE_VERSION}.tgz`,
    );
  }
  assert.equal(lock.packages[""].optionalDependencies.fsevents, "^2.3.3");
  assert.equal(
    lock.packages["node_modules/fsevents"].version,
    "2.3.3",
    "an unrelated optional entry must keep its version",
  );
  assert.equal(
    lock.packages["node_modules/fsevents"].resolved,
    "https://registry.npmjs.org/fsevents/-/fsevents-2.3.3.tgz",
  );
  assert.equal(lock.packages["node_modules/typescript"].version, "5.6.3");
  assert.equal(lock.lockfileVersion, 3, "lockfile format must not be migrated");

  // 4. Cargo workspace version, with the rest of the manifest intact.
  const cargo = readText(files.cargo);
  assert.match(cargo, new RegExp(`\\[workspace\\.package\\]\\nversion = "${FIXTURE_VERSION}"`));
  assert.match(cargo, /members = \[\n {2}"crates\/revision-core",\n {2}"apps\/desktop\/src-tauri",\n\]/);
  assert.match(cargo, /\nrust-version = "1\.85"\n/);

  // 5. Tauri config.
  const tauri = readJson(files.tauri);
  assert.equal(tauri.version, FIXTURE_VERSION);
  assert.deepEqual(tauri.bundle, { active: true, targets: "all" });

  // 6. Formatting is preserved: only the version/resolved lines moved.
  const after = snapshot(directory);
  const manifestChanges = changedLines(before.manifest, after.manifest);
  assert.equal(
    manifestChanges.length,
    PIN_NAMES.length,
    "only the four optionalDependencies pin values may change",
  );
  // Changed in place: same key order, same indentation, one line per pin.
  assert.deepEqual(
    manifestChanges.map((entry) => entry.after),
    PIN_NAMES.map((name) => `"${name}": "${FIXTURE_VERSION}",`),
    "root pins keep their key order and indentation",
  );
  assert.deepEqual(
    Object.keys(JSON.parse(after.manifest)),
    Object.keys(JSON.parse(before.manifest)),
    "the root manifest keeps its key order",
  );
  for (const platform of PLATFORMS) {
    const changed = changedLines(before.npm[platform], after.npm[platform]);
    assert.equal(changed.length, 1, `${platform} must change exactly one line`);
    assert.equal(changed[0].after, `"version": "${FIXTURE_VERSION}",`);
  }
  assert.equal(changedLines(before.cargo, after.cargo).length, 1);
  assert.equal(changedLines(before.tauri, after.tauri).length, 1);
  for (const entry of changedLines(before.lock, after.lock)) {
    assert.match(
      entry.after,
      /"version"|"resolved"|"@maphicalyng\/revision-/,
      `unexpected lock line change: ${JSON.stringify(entry)}`,
    );
    assert.doesNotMatch(
      entry.before + entry.after,
      /fsevents|typescript/,
      `unrelated lock entries must not change: ${JSON.stringify(entry)}`,
    );
  }
  assert.ok(after.manifest.endsWith("\n") && after.lock.endsWith("\n"));
});

test("a second sync is a no-op and --check passes on the synced tree", (t) => {
  const directory = makeFixture(t);

  assert.equal(run(directory).status, 0);
  const synced = snapshot(directory);

  const again = run(directory);
  assert.equal(again.status, 0, again.stderr);
  assert.match(again.stdout, new RegExp(`all manifests report ${FIXTURE_VERSION}`));
  assert.deepEqual(snapshot(directory), synced, "a repeat run must not rewrite anything");

  const check = run(directory, ["--check"]);
  assert.equal(check.status, 0, check.stderr);
  assert.equal(check.stdout.trim(), `sync-version: all manifests report ${FIXTURE_VERSION}`);
  assert.deepEqual(snapshot(directory), synced, "--check must never write");
});

test("--check fails on a stale optionalDependency pin and does not write", (t) => {
  const directory = makeFixture(t);
  const files = fixturePaths(directory);
  assert.equal(run(directory).status, 0);

  const manifest = readJson(files.manifest);
  manifest.optionalDependencies[PIN_NAMES[2]] = "0.0.0";
  writeFileSync(files.manifest, json(manifest));
  const mutated = readText(files.manifest);

  const check = run(directory, ["--check"]);
  assert.equal(check.status, 1, "an inconsistent pin must fail the release gate");
  assert.match(check.stderr, /package\.json: optionalDependencies/);
  assert.match(check.stderr, new RegExp(`${PIN_NAMES[2]} is 0\\.0\\.0, expected ${FIXTURE_VERSION}`));
  assert.match(check.stderr, /1 file\(s\) out of sync/);
  assert.equal(readText(files.manifest), mutated, "--check must leave the tree alone");

  // The fix mode repairs exactly that pin and nothing else.
  const fixed = run(directory);
  assert.equal(fixed.status, 0, fixed.stderr);
  assert.equal(readJson(files.manifest).optionalDependencies[PIN_NAMES[2]], FIXTURE_VERSION);
  assert.equal(run(directory, ["--check"]).status, 0);
});

test("--check fails for every other drifted version surface", async (t) => {
  const cases = [
    {
      name: "a platform manifest version",
      mutate: (directory) => {
        const file = fixturePaths(directory).npm["linux-x64"];
        const data = JSON.parse(readText(file));
        data.version = "0.0.1";
        writeFileSync(file, json(data));
        return "npm/linux-x64/package.json: version is 0.0.1";
      },
    },
    {
      name: "the lockfile top-level version",
      mutate: (directory) => {
        const file = fixturePaths(directory).lock;
        const data = JSON.parse(readText(file));
        data.version = "0.0.1";
        writeFileSync(file, json(data));
        return "package-lock.json: version is 0.0.1";
      },
    },
    {
      name: "the lockfile root entry",
      mutate: (directory) => {
        const file = fixturePaths(directory).lock;
        const data = JSON.parse(readText(file));
        data.packages[""].version = "0.0.1";
        writeFileSync(file, json(data));
        return 'package-lock.json: packages[""].version is 0.0.1';
      },
    },
    {
      name: "a lockfile root optional pin",
      mutate: (directory) => {
        const file = fixturePaths(directory).lock;
        const data = JSON.parse(readText(file));
        data.packages[""].optionalDependencies[PIN_NAMES[1]] = "0.0.1";
        writeFileSync(file, json(data));
        return `package-lock.json: packages[""].optionalDependencies.${PIN_NAMES[1]} is 0.0.1`;
      },
    },
    {
      name: "a lockfile platform entry version",
      mutate: (directory) => {
        const file = fixturePaths(directory).lock;
        const data = JSON.parse(readText(file));
        data.packages[`node_modules/${PIN_NAMES[0]}`].version = "0.0.1";
        writeFileSync(file, json(data));
        return `package-lock.json: node_modules/${PIN_NAMES[0]}.version is 0.0.1`;
      },
    },
    {
      name: "a lockfile resolved tarball",
      mutate: (directory) => {
        const file = fixturePaths(directory).lock;
        const data = JSON.parse(readText(file));
        data.packages[`node_modules/${PIN_NAMES[3]}`].resolved =
          `https://registry.npmjs.org/${PIN_NAMES[3]}/-/revision-win32-x64-0.0.1.tgz`;
        writeFileSync(file, json(data));
        return `package-lock.json: node_modules/${PIN_NAMES[3]}.resolved is`;
      },
    },
    {
      name: "the Cargo workspace version",
      mutate: (directory) => {
        const file = fixturePaths(directory).cargo;
        writeFileSync(file, readText(file).replace(/version = "[^"]*"/, 'version = "0.0.1"'));
        return "Cargo.toml: workspace.package.version is 0.0.1";
      },
    },
    {
      name: "the Tauri config version",
      mutate: (directory) => {
        const file = fixturePaths(directory).tauri;
        const data = JSON.parse(readText(file));
        data.version = "0.0.1";
        writeFileSync(file, json(data));
        return "apps/desktop/src-tauri/tauri.conf.json: version is 0.0.1";
      },
    },
  ];

  for (const item of cases) {
    await t.test(item.name, (subtest) => {
      const directory = makeFixture(subtest);
      assert.equal(run(directory).status, 0);
      const expected = item.mutate(directory);
      const mutated = snapshot(directory);

      const check = run(directory, ["--check"]);
      assert.equal(check.status, 1, `${item.name} must fail --check`);
      assert.ok(
        check.stderr.includes(expected),
        `expected ${JSON.stringify(expected)} in stderr, got:\n${check.stderr}`,
      );
      assert.deepEqual(snapshot(directory), mutated, "--check must not repair anything");

      // And the fix mode converges, so the same drift cannot survive a sync.
      const fixed = run(directory);
      assert.equal(fixed.status, 0, fixed.stderr);
      assert.equal(run(directory, ["--check"]).status, 0, `${item.name} must be repairable`);
    });
  }
});

test("structural drift that a version bump cannot fix fails both modes", async (t) => {
  await t.test("a missing optionalDependency pin", (subtest) => {
    const directory = makeFixture(subtest);
    const file = fixturePaths(directory).manifest;
    const manifest = readJson(file);
    delete manifest.optionalDependencies[PIN_NAMES[1]];
    writeFileSync(file, json(manifest));

    for (const args of [[], ["--check"]]) {
      const result = run(directory, args);
      assert.equal(result.status, 1);
      assert.match(result.stderr, /optionalDependencies has no pin/);
      assert.match(result.stderr, /structural problem/);
    }
  });

  await t.test("a pin with no package under npm/", (subtest) => {
    const directory = makeFixture(subtest);
    const file = fixturePaths(directory).manifest;
    const manifest = readJson(file);
    manifest.optionalDependencies[`${SCOPE}linux-arm64`] = STALE_VERSION;
    writeFileSync(file, json(manifest));

    const result = run(directory, ["--check"]);
    assert.equal(result.status, 1);
    assert.match(result.stderr, /no such package exists under npm\//);
  });

  await t.test("a Cargo manifest without [workspace.package]", (subtest) => {
    const directory = makeFixture(subtest);
    writeFileSync(path.join(directory, "Cargo.toml"), '[workspace]\nmembers = []\n');

    const result = run(directory);
    assert.equal(result.status, 1);
    assert.match(result.stderr, /Cargo\.toml: no \[workspace\.package\] version/);
  });
});

test("a prerelease root version repins every platform tarball URL", (t) => {
  const version = "10.0.0-rc.2";
  const directory = makeFixture(t, version);
  const files = fixturePaths(directory);

  const result = run(directory);
  assert.equal(result.status, 0, result.stderr);

  const lock = readJson(files.lock);
  assert.equal(lock.version, version);
  for (const name of PIN_NAMES) {
    const platform = name.slice(SCOPE.length);
    assert.equal(lock.packages[""].optionalDependencies[name], version);
    const entry = lock.packages[`node_modules/${name}`];
    assert.equal(entry.version, version);
    // The version is replaced whole; a prerelease suffix must not be appended
    // to the previous version ("-0.1.0-10.0.0-rc.2.tgz").
    assert.equal(
      entry.resolved,
      `https://registry.npmjs.org/${SCOPE}${platform}/-/revision-${platform}-${version}.tgz`,
      `${name} resolved URL must be exactly repinned`,
    );
  }
  assert.equal(run(directory, ["--check"]).status, 0);
});

test("the checked-in tree is in sync with its own package.json", () => {
  const version = readJson(path.join(ROOT, "package.json")).version;
  const result = spawnSync(process.execPath, [path.join(ROOT, "scripts/sync-version.mjs"), "--check"], {
    cwd: ROOT,
    encoding: "utf8",
  });
  assert.equal(result.status, 0, `run "npm run version:sync":\n${result.stderr}`);
  assert.equal(result.stdout.trim(), `sync-version: all manifests report ${version}`);

  const manifest = readJson(path.join(ROOT, "package.json"));
  for (const name of Object.keys(manifest.optionalDependencies).filter((key) =>
    key.startsWith(SCOPE),
  )) {
    assert.equal(manifest.optionalDependencies[name], version, `${name} must track ${version}`);
  }
});
